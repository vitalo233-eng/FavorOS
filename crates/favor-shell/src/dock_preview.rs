//! Dock window preview popover (`DockPreviewWindow`) embedded Slint layer:
//! live aspect-preserving window thumbnails on dock icon hover/click, Aero Peek hover reporting,
//! middle-click / close-button window closing, vertical/horizontal positioning, wheel scrolling,
//! and hover/hide delay + slide-along state machine.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, Model, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::{DockPosition, Settings};

use crate::apps;
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::overview::{app_tile_style, RgbaThumb};
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{AppIcons, DockPreviewItem, DockPreviewWindow, Icons, Theme};

/// Maximum number of individual window thumbnails shown before collapsing extras into "+N".
pub const MAX_PREVIEW_THUMBS: usize = 8;
/// Delay before opening the preview popover when hovering a running dock icon from rest.
pub const DOCK_PREVIEW_SHOW_DELAY: Duration = Duration::from_millis(350);
/// Grace delay before hiding the preview popover after the pointer leaves both dock and popover.
pub const DOCK_PREVIEW_HIDE_DELAY: Duration = Duration::from_millis(250);
/// Appear / disappear transition duration (scale 0.96→1.0 + opacity).
pub const DOCK_PREVIEW_ANIM_DURATION: Duration = Duration::from_millis(140);
/// Aero Peek fade duration when hovering / leaving a preview thumbnail.
pub const DOCK_PREVIEW_PEEK_DURATION: Duration = Duration::from_millis(150);
/// Minimum interval between live thumbnail refreshes while the preview is open (≤ 10 Hz).
pub const DOCK_PREVIEW_THUMB_INTERVAL: Duration = Duration::from_millis(100);

pub const SHADOW_PAD_X: f32 = 24.0;
pub const SHADOW_PAD_TOP: f32 = 20.0;
pub const SHADOW_PAD_BOTTOM: f32 = 28.0;

const THUMB_TARGET_H: f32 = 148.0;
const THUMB_MIN_H: f32 = 100.0;
const THUMB_MIN_W: f32 = 112.0;
const THUMB_MAX_W: f32 = 264.0;
const VERT_THUMB_MAX_W: f32 = 220.0;
const VERT_THUMB_TARGET_H: f32 = 140.0;
const CARD_PAD: f32 = 8.0;
const CARD_HEADER_H: f32 = 24.0;
const CARD_HEADER_GAP: f32 = 6.0;
const CARD_GAP: f32 = 10.0;
const PANEL_PAD: f32 = 12.0;
const OVERFLOW_BADGE_W: f32 = 52.0;
const OVERFLOW_BADGE_H: f32 = 38.0;
const PREVIEW_DOCK_GAP: f32 = 20.0;
const SCREEN_MARGIN: f32 = 12.0;
const TOP_BAR_CLEARANCE: f32 = 38.0;
const SCROLL_STEP_PX: f32 = 72.0;

/// Snapshot of one window entry displayed inside the dock preview popover.
#[derive(Debug, Clone)]
pub struct DockPreviewWindowInput {
    pub window_id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub minimized: bool,
    pub focused: bool,
    /// Window logical frame dimensions `(width, height)` used to preserve thumbnail aspect ratio.
    pub size: (f32, f32),
    pub thumb: Option<RgbaThumb>,
}

/// User interactions emitted by `DockPreviewLayer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockPreviewAction {
    ActivateWindow(u64),
    CloseWindow(u64),
    HoverChanged(Option<u64>),
}

/// Computed dimensions of a single thumbnail card inside the preview popover.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewCardLayout {
    pub thumb_w: f32,
    pub thumb_h: f32,
    pub card_w: f32,
    pub card_h: f32,
}

/// Complete output-local layout of the dock preview popover and its cards.
#[derive(Debug, Clone, PartialEq)]
pub struct DockPreviewLayout {
    pub vertical: bool,
    pub panel_rect: RectF,
    pub window_rect: RectF,
    pub cards: Vec<PreviewCardLayout>,
    pub uniform_card_w: f32,
    pub uniform_card_h: f32,
    pub overflow_count: usize,
    pub content_span: f32,
    pub viewport_span: f32,
    pub max_scroll: f32,
}

/// Computes aspect-preserving card sizes, overflow count, scroll bounds, and screen-clamped
/// popover placement relative to `icon_rect` and `dock_resting`.
pub fn compute_dock_preview_layout(
    output_w: f32,
    output_h: f32,
    position: DockPosition,
    dock_resting: RectF,
    icon_rect: RectF,
    window_sizes: &[(f32, f32)],
) -> DockPreviewLayout {
    let out_w = output_w.max(240.0);
    let out_h = output_h.max(240.0);
    let visible_count = window_sizes.len().min(MAX_PREVIEW_THUMBS);
    let overflow_count = window_sizes.len().saturating_sub(MAX_PREVIEW_THUMBS);
    let vertical = matches!(position, DockPosition::Left | DockPosition::Right);

    let aspects: Vec<f32> = window_sizes
        .iter()
        .take(visible_count)
        .map(|&(w, h)| {
            if w.is_finite() && h.is_finite() && w > 1.0 && h > 1.0 {
                (w / h).clamp(0.5, 2.4)
            } else {
                16.0 / 10.0
            }
        })
        .collect();

    if !vertical {
        let max_panel_w = (out_w - 2.0 * SCREEN_MARGIN).max(200.0);
        let max_viewport_w = (max_panel_w - 2.0 * PANEL_PAD).max(120.0);

        let build_row = |thumb_h: f32| -> (Vec<PreviewCardLayout>, f32, f32) {
            let card_h = (CARD_HEADER_H + CARD_HEADER_GAP + thumb_h + 2.0 * CARD_PAD).round();
            let mut cards = Vec::with_capacity(aspects.len());
            let mut content_w = 0.0_f32;
            for (idx, &aspect) in aspects.iter().enumerate() {
                let thumb_w = (thumb_h * aspect).round().clamp(THUMB_MIN_W, THUMB_MAX_W);
                let card_w = (thumb_w + 2.0 * CARD_PAD).round();
                if idx > 0 {
                    content_w += CARD_GAP;
                }
                content_w += card_w;
                cards.push(PreviewCardLayout {
                    thumb_w,
                    thumb_h: thumb_h.round(),
                    card_w,
                    card_h,
                });
            }
            if overflow_count > 0 {
                if !cards.is_empty() {
                    content_w += CARD_GAP;
                }
                content_w += OVERFLOW_BADGE_W;
            }
            (cards, content_w, card_h)
        };

        let (mut cards, mut content_w, mut card_h) = build_row(THUMB_TARGET_H);
        if content_w > max_viewport_w && !aspects.is_empty() {
            // Shrink thumbnail height down to THUMB_MIN_H (100 px) to fit the available screen width.
            let overhead = (aspects.len().saturating_sub(1) as f32) * CARD_GAP
                + (aspects.len() as f32) * (2.0 * CARD_PAD)
                + if overflow_count > 0 {
                    CARD_GAP + OVERFLOW_BADGE_W
                } else {
                    0.0
                };
            let avail_thumbs = (max_viewport_w - overhead).max(1.0);
            let sum_aspects: f32 = aspects.iter().copied().sum::<f32>().max(0.5);
            let shrunk_h = (avail_thumbs / sum_aspects).clamp(THUMB_MIN_H, THUMB_TARGET_H);
            let (c2, cw2, ch2) = build_row(shrunk_h);
            cards = c2;
            content_w = cw2;
            card_h = ch2;
        }

        let panel_w = (content_w + 2.0 * PANEL_PAD).min(max_panel_w).ceil().max(120.0);
        let panel_h = (card_h + 2.0 * PANEL_PAD).ceil();
        let badge_reserve = if overflow_count > 0 {
            CARD_GAP + OVERFLOW_BADGE_W
        } else {
            0.0
        };
        let cards_content_w = (content_w - badge_reserve).max(0.0);
        let viewport_w = (panel_w - 2.0 * PANEL_PAD - badge_reserve).max(1.0);
        let max_scroll = (cards_content_w - viewport_w).max(0.0);

        let icon_cx = icon_rect.x + icon_rect.w * 0.5;
        let ideal_x = icon_cx - panel_w * 0.5;
        let max_x = (out_w - SCREEN_MARGIN - panel_w).max(SCREEN_MARGIN);
        let panel_x = ideal_x.clamp(SCREEN_MARGIN, max_x).round();
        let panel_y = (dock_resting.y - PREVIEW_DOCK_GAP - panel_h)
            .max(TOP_BAR_CLEARANCE)
            .round();

        let panel_rect = RectF::new(panel_x, panel_y, panel_w, panel_h);
        let window_rect = RectF::new(
            panel_rect.x - SHADOW_PAD_X,
            panel_rect.y - SHADOW_PAD_TOP,
            panel_rect.w + 2.0 * SHADOW_PAD_X,
            panel_rect.h + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM,
        );
        let uniform_card_w = cards.first().map(|c| c.card_w).unwrap_or(180.0);
        DockPreviewLayout {
            vertical: false,
            panel_rect,
            window_rect,
            cards,
            uniform_card_w,
            uniform_card_h: card_h,
            overflow_count,
            content_span: content_w,
            viewport_span: viewport_w,
            max_scroll,
        }
    } else {
        let max_panel_h = (out_h - TOP_BAR_CLEARANCE - SCREEN_MARGIN).max(200.0);
        let max_viewport_h = (max_panel_h - 2.0 * PANEL_PAD).max(120.0);

        let build_col = |thumb_max_h: f32| -> (Vec<PreviewCardLayout>, f32, f32) {
            let mut max_thumb_w = THUMB_MIN_W;
            let mut raw: Vec<(f32, f32)> = Vec::with_capacity(aspects.len());
            for &aspect in &aspects {
                let mut tw = (thumb_max_h * aspect).round();
                let mut th = thumb_max_h.round();
                if tw > VERT_THUMB_MAX_W {
                    tw = VERT_THUMB_MAX_W;
                    th = (tw / aspect).round().clamp(THUMB_MIN_H.min(thumb_max_h), thumb_max_h);
                } else if tw < THUMB_MIN_W {
                    tw = THUMB_MIN_W;
                }
                max_thumb_w = max_thumb_w.max(tw);
                raw.push((tw, th));
            }
            let uniform_card_w = (max_thumb_w + 2.0 * CARD_PAD).round();
            let mut cards = Vec::with_capacity(raw.len());
            let mut content_h = 0.0_f32;
            for (idx, (tw, th)) in raw.into_iter().enumerate() {
                let card_h = (CARD_HEADER_H + CARD_HEADER_GAP + th + 2.0 * CARD_PAD).round();
                if idx > 0 {
                    content_h += CARD_GAP;
                }
                content_h += card_h;
                cards.push(PreviewCardLayout {
                    thumb_w: tw,
                    thumb_h: th,
                    card_w: uniform_card_w,
                    card_h,
                });
            }
            if overflow_count > 0 {
                if !cards.is_empty() {
                    content_h += CARD_GAP;
                }
                content_h += OVERFLOW_BADGE_H;
            }
            (cards, content_h, uniform_card_w)
        };

        let (mut cards, mut content_h, mut uniform_card_w) = build_col(VERT_THUMB_TARGET_H);
        if content_h > max_viewport_h && !aspects.is_empty() {
            let fixed_per_card = CARD_HEADER_H + CARD_HEADER_GAP + 2.0 * CARD_PAD;
            let overhead = (aspects.len().saturating_sub(1) as f32) * CARD_GAP
                + (aspects.len() as f32) * fixed_per_card
                + if overflow_count > 0 {
                    CARD_GAP + OVERFLOW_BADGE_H
                } else {
                    0.0
                };
            let avail_thumbs = (max_viewport_h - overhead).max(1.0);
            let shrunk_h = (avail_thumbs / aspects.len() as f32).clamp(THUMB_MIN_H, VERT_THUMB_TARGET_H);
            let (c2, ch2, cw2) = build_col(shrunk_h);
            cards = c2;
            content_h = ch2;
            uniform_card_w = cw2;
        }

        let panel_w = (uniform_card_w + 2.0 * PANEL_PAD).ceil();
        let panel_h = (content_h + 2.0 * PANEL_PAD).min(max_panel_h).ceil().max(120.0);
        let badge_reserve = if overflow_count > 0 {
            CARD_GAP + OVERFLOW_BADGE_H
        } else {
            0.0
        };
        let cards_content_h = (content_h - badge_reserve).max(0.0);
        let viewport_h = (panel_h - 2.0 * PANEL_PAD - badge_reserve).max(1.0);
        let max_scroll = (cards_content_h - viewport_h).max(0.0);

        let icon_cy = icon_rect.y + icon_rect.h * 0.5;
        let ideal_y = icon_cy - panel_h * 0.5;
        let max_y = (out_h - SCREEN_MARGIN - panel_h).max(TOP_BAR_CLEARANCE);
        let panel_y = ideal_y.clamp(TOP_BAR_CLEARANCE, max_y).round();
        let panel_x = match position {
            DockPosition::Left => (dock_resting.right() + PREVIEW_DOCK_GAP)
                .min((out_w - SCREEN_MARGIN - panel_w).max(SCREEN_MARGIN))
                .round(),
            DockPosition::Right => (dock_resting.x - PREVIEW_DOCK_GAP - panel_w)
                .max(SCREEN_MARGIN)
                .round(),
            DockPosition::Bottom => SCREEN_MARGIN,
        };

        let panel_rect = RectF::new(panel_x, panel_y, panel_w, panel_h);
        let window_rect = RectF::new(
            panel_rect.x - SHADOW_PAD_X,
            panel_rect.y - SHADOW_PAD_TOP,
            panel_rect.w + 2.0 * SHADOW_PAD_X,
            panel_rect.h + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM,
        );
        let uniform_card_h = cards.first().map(|c| c.card_h).unwrap_or(160.0);
        DockPreviewLayout {
            vertical: true,
            panel_rect,
            window_rect,
            cards,
            uniform_card_w,
            uniform_card_h,
            overflow_count,
            content_span: content_h,
            viewport_span: viewport_h,
            max_scroll,
        }
    }
}

/// Action emitted by [`DockPreviewHoverState`] when hover/hide timers fire or the pointer slides
/// between running dock icons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewHoverAction {
    None,
    ShowImmediate(String),
    HideImmediate,
}

/// Deterministic state machine for dock preview hover delay (~350 ms), hide grace delay (~250 ms),
/// and instant "slide-along" switching when moving between adjacent running dock icons.
#[derive(Debug, Clone, Default)]
pub struct DockPreviewHoverState {
    open_app: Option<String>,
    pending_show: Option<(String, Duration)>,
    pending_hide_at: Option<Duration>,
    pointer_in_preview: bool,
}

impl DockPreviewHoverState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_app(&self) -> Option<&str> {
        self.open_app.as_deref()
    }

    pub fn pointer_in_preview(&self) -> bool {
        self.pointer_in_preview
    }

    /// Updates hover state when the hovered running app on the dock changes (or becomes `None`).
    pub fn on_dock_hover(
        &mut self,
        hovered_running_app: Option<&str>,
        now: Duration,
        enabled: bool,
    ) -> PreviewHoverAction {
        if !enabled {
            self.pending_show = None;
            self.pending_hide_at = None;
            if self.open_app.take().is_some() {
                self.pointer_in_preview = false;
                return PreviewHoverAction::HideImmediate;
            }
            return PreviewHoverAction::None;
        }

        match hovered_running_app {
            Some(app_id) => {
                self.pending_hide_at = None;
                if self.open_app.as_deref() == Some(app_id) {
                    self.pending_show = None;
                    return PreviewHoverAction::None;
                }
                if self.open_app.is_some() {
                    // Slide-along: preview is already open for another app -> switch immediately.
                    self.open_app = Some(app_id.to_string());
                    self.pending_show = None;
                    return PreviewHoverAction::ShowImmediate(app_id.to_string());
                }
                if self
                    .pending_show
                    .as_ref()
                    .is_some_and(|(id, _)| id == app_id)
                {
                    return PreviewHoverAction::None;
                }
                self.pending_show = Some((app_id.to_string(), now + DOCK_PREVIEW_SHOW_DELAY));
                PreviewHoverAction::None
            }
            None => {
                self.pending_show = None;
                if self.open_app.is_some()
                    && !self.pointer_in_preview
                    && self.pending_hide_at.is_none()
                {
                    self.pending_hide_at = Some(now + DOCK_PREVIEW_HIDE_DELAY);
                }
                PreviewHoverAction::None
            }
        }
    }

    /// Records that the pointer entered the preview popover, cancelling any pending hide delay.
    pub fn on_preview_enter(&mut self) {
        self.pointer_in_preview = true;
        self.pending_hide_at = None;
    }

    /// Records that the pointer left the preview popover; arms hide delay if not hovering a
    /// running dock icon.
    pub fn on_preview_leave(&mut self, dock_hovered_running_app: Option<&str>, now: Duration) {
        self.pointer_in_preview = false;
        if dock_hovered_running_app.is_none() && self.open_app.is_some() {
            self.pending_hide_at = Some(now + DOCK_PREVIEW_HIDE_DELAY);
        }
    }

    /// Marks the preview as explicitly opened (e.g. clicking a multi-window dock icon).
    pub fn on_explicit_open(&mut self, app_id: &str) {
        self.open_app = Some(app_id.to_string());
        self.pending_show = None;
        self.pending_hide_at = None;
    }

    /// Immediately clears all open/pending state (Esc, outside click, drag, context menu, etc.).
    pub fn on_force_close(&mut self) {
        self.open_app = None;
        self.pending_show = None;
        self.pending_hide_at = None;
        self.pointer_in_preview = false;
    }

    /// Advances hover/hide timers at `now`, returning any triggered open/close transition.
    pub fn tick(&mut self, now: Duration) -> PreviewHoverAction {
        if let Some((_, deadline)) = self.pending_show.as_ref() {
            if now >= *deadline {
                if let Some((app_id, _)) = self.pending_show.take() {
                    self.open_app = Some(app_id.clone());
                    self.pending_hide_at = None;
                    return PreviewHoverAction::ShowImmediate(app_id);
                }
            }
        }
        if let Some(deadline) = self.pending_hide_at {
            if now >= deadline {
                self.pending_hide_at = None;
                if !self.pointer_in_preview && self.open_app.take().is_some() {
                    return PreviewHoverAction::HideImmediate;
                }
            }
        }
        PreviewHoverAction::None
    }

    /// Earliest pending timer deadline, if any, for arming a single one-shot calloop timer.
    pub fn next_deadline(&self) -> Option<Duration> {
        let a = self.pending_show.as_ref().map(|(_, d)| *d);
        let b = self.pending_hide_at;
        match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (Some(x), None) => Some(x),
            (None, Some(y)) => Some(y),
            (None, None) => None,
        }
    }
}

/// Embedded Slint `DockPreviewWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct DockPreviewLayer {
    component: DockPreviewWindow,
    adapter: Rc<LayerWindowAdapter>,
    raw_actions: Rc<RefCell<Vec<RawPreviewAction>>>,
    output_size: (u32, u32),
    scale: f32,
    data_dirs: Vec<PathBuf>,
    icon_overrides: favor_config::Icons,
    open: bool,
    app_id: String,
    app_title: String,
    icon_name: String,
    position: DockPosition,
    dock_resting: RectF,
    icon_rect: RectF,
    active_workspace: u32,
    items: Vec<DockPreviewWindowInput>,
    thumbs: HashMap<u64, Image>,
    layout: DockPreviewLayout,
    scroll_offset: f32,
    hovered_window_id: Option<u64>,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
    /// The cards' model, updated row by row: replacing it on every live-thumbnail refresh
    /// recreated the cards, which reset their hover (the highlight blinked) and lost a click
    /// on the close button pressed on the old card.
    model: Rc<VecModel<DockPreviewItem>>,
}

#[derive(Debug, Clone, Copy)]
enum RawPreviewAction {
    Activate(usize),
    Close(usize),
    Hover(i32),
}

impl DockPreviewLayer {
    /// Creates a GPU-accelerated `DockPreviewWindow` layer sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = 288u32;
        let init_h = 248u32;
        let phys_w = ((init_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((init_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, phys_w, phys_h)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            init_w,
            init_h,
            scale,
            favor_root,
            settings,
        )
    }

    /// Creates a software-rendered `DockPreviewWindow` layer (Pixman fallback and tests).
    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let scale = sanitize_scale(scale);
        let init_w = 288u32;
        let init_h = 248u32;
        let adapter = LayerWindowAdapter::new_software(
            init_w,
            init_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(
            adapter,
            (output_w.max(1), output_h.max(1)),
            init_w,
            init_h,
            scale,
            favor_root,
            settings,
        )
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_size: (u32, u32),
        init_w: u32,
        init_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), DockPreviewWindow::new)
            .map_err(|e| format!("DockPreviewWindow::new failed: {e}"))?;

        let raw_actions = Rc::new(RefCell::new(Vec::new()));
        {
            let q = raw_actions.clone();
            component.on_activate_window(move |idx| {
                if idx >= 0 {
                    q.borrow_mut().push(RawPreviewAction::Activate(idx as usize));
                }
            });
        }
        {
            let q = raw_actions.clone();
            component.on_close_window(move |idx| {
                if idx >= 0 {
                    q.borrow_mut().push(RawPreviewAction::Close(idx as usize));
                }
            });
        }
        {
            let q = raw_actions.clone();
            component.on_hover_changed(move |idx| {
                q.borrow_mut().push(RawPreviewAction::Hover(idx));
            });
        }

        component
            .show()
            .map_err(|e| format!("DockPreviewWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(init_w, init_h, scale);

        let data_dirs = apps::data_dirs(&favor_root.join("flatpak"));
        let empty_layout = compute_dock_preview_layout(
            output_size.0 as f32,
            output_size.1 as f32,
            settings.dock.position,
            RectF::new(0.0, output_size.1 as f32 - 70.0, output_size.0 as f32, 60.0),
            RectF::new(output_size.0 as f32 * 0.5 - 22.0, output_size.1 as f32 - 60.0, 44.0, 44.0),
            &[],
        );

        let mut layer = Self {
            component,
            adapter,
            raw_actions,
            output_size,
            scale,
            data_dirs,
            icon_overrides: settings.icons.clone(),
            open: false,
            app_id: String::new(),
            app_title: String::new(),
            icon_name: String::new(),
            position: settings.dock.position,
            dock_resting: RectF::new(0.0, 0.0, 1.0, 1.0),
            icon_rect: RectF::new(0.0, 0.0, 44.0, 44.0),
            active_workspace: 1,
            items: Vec::new(),
            thumbs: HashMap::new(),
            layout: empty_layout,
            scroll_offset: 0.0,
            hovered_window_id: None,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
            model: Rc::new(VecModel::default()),
        };
        layer.component.set_items(ModelRc::from(layer.model.clone()));
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn app_id(&self) -> Option<&str> {
        self.open.then_some(self.app_id.as_str())
    }

    pub fn position(&self) -> DockPosition {
        self.position
    }

    pub fn window_rect(&self) -> RectF {
        self.layout.window_rect.times(crate::elements())
    }

    pub fn panel_rect(&self) -> RectF {
        self.layout.panel_rect.times(crate::elements())
    }

    pub fn layout(&self) -> &DockPreviewLayout {
        &self.layout
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    pub fn hovered_window_id(&self) -> Option<u64> {
        self.hovered_window_id
    }

    pub fn items(&self) -> &[DockPreviewWindowInput] {
        &self.items
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn pointer_inside(&self) -> bool {
        self.pointer_inside.get()
    }

    pub fn resize_output(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let (output_w, output_h, scale) = crate::inner_output(output_w, output_h, scale);
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let changed = self.output_size != (output_w, output_h) || (self.scale - scale).abs() > 1e-4;
        self.output_size = (output_w, output_h);
        self.scale = scale;
        if changed && self.open {
            self.recompute_and_push();
        }
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        let icons_changed = self.icon_overrides != settings.icons;
        if icons_changed {
            self.icon_overrides = settings.icons.clone();
            crate::dock::clear_real_icons_cache();
        }
        self.position = settings.dock.position;
        if self.open {
            if icons_changed {
                self.push_model_only();
            }
            self.adapter.request_redraw_now();
        }
    }

    /// Opens (or switches) the dock preview popover for `app_id` with its windows.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        app_id: &str,
        app_title: &str,
        icon_name: &str,
        items: Vec<DockPreviewWindowInput>,
        active_workspace: u32,
        position: DockPosition,
        dock_resting: RectF,
        icon_rect: RectF,
    ) -> bool {
        if items.is_empty() {
            self.close();
            return false;
        }
        let switched_app = !self.open || self.app_id != app_id;
        self.app_id = app_id.to_string();
        self.app_title = app_title.to_string();
        self.icon_name = icon_name.to_string();
        self.active_workspace = active_workspace;
        self.position = position;
        self.dock_resting = dock_resting.times(1.0 / crate::elements());
        self.icon_rect = icon_rect.times(1.0 / crate::elements());
        if switched_app {
            self.scroll_offset = 0.0;
            self.hovered_window_id = None;
            self.component.set_hovered_index(-1);
        }

        // Preserve any previously rendered images for windows that stay open.
        for it in &items {
            if let Some(ref raw) = it.thumb {
                self.thumbs.insert(it.window_id, raw.to_slint_image());
            }
        }
        self.thumbs
            .retain(|wid, _| items.iter().any(|it| it.window_id == *wid));

        self.items = items;
        self.open = true;
        self.raw_actions.borrow_mut().clear();
        self.recompute_and_push();
        true
    }

    /// Updates thumbnails for currently displayed windows without recreating layout.
    pub fn update_thumbs(&mut self, rendered: &[(u64, RgbaThumb)]) {
        if !self.open || rendered.is_empty() {
            return;
        }
        let mut changed = false;
        for (wid, raw) in rendered {
            if self.items.iter().take(MAX_PREVIEW_THUMBS).any(|it| it.window_id == *wid) {
                self.thumbs.insert(*wid, raw.to_slint_image());
                changed = true;
            }
        }
        if changed {
            self.push_model_only();
        }
    }

    /// Returns `(window_id, target_phys_w, target_phys_h, minimized)` for every card currently
    /// visible inside the popover viewport (at most `MAX_PREVIEW_THUMBS`), scaled by output scale.
    pub fn visible_thumb_requests(&self) -> Vec<(u64, u32, u32, bool)> {
        if !self.open {
            return Vec::new();
        }
        let render_scale = self.scale.clamp(1.0, 2.0);
        let view_start = self.scroll_offset;
        let view_end = view_start + self.layout.viewport_span;
        let mut cursor = 0.0_f32;
        let mut out = Vec::new();

        for (idx, (item, card)) in self
            .items
            .iter()
            .take(MAX_PREVIEW_THUMBS)
            .zip(self.layout.cards.iter())
            .enumerate()
        {
            if idx > 0 {
                cursor += CARD_GAP;
            }
            let span = if self.layout.vertical {
                card.card_h
            } else {
                card.card_w
            };
            let item_end = cursor + span;
            if item_end >= view_start - 1.0 && cursor <= view_end + 1.0 {
                let pw = (card.thumb_w * render_scale).round().max(16.0) as u32;
                let ph = (card.thumb_h * render_scale).round().max(16.0) as u32;
                out.push((item.window_id, pw, ph, item.minimized));
            }
            cursor = item_end;
        }
        out
    }

    /// Closes the preview popover and clears transient state.
    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.app_id.clear();
            self.app_title.clear();
            self.icon_name.clear();
            self.items.clear();
            self.thumbs.clear();
            self.scroll_offset = 0.0;
            self.hovered_window_id = None;
            self.pointer_inside.set(false);
            self.raw_actions.borrow_mut().clear();
            self.component.set_hovered_index(-1);
            self.model.set_vec(Vec::new());
        }
    }

    fn recompute_and_push(&mut self) {
        let sizes: Vec<(f32, f32)> = self.items.iter().map(|it| it.size).collect();
        self.layout = compute_dock_preview_layout(
            self.output_size.0 as f32,
            self.output_size.1 as f32,
            self.position,
            self.dock_resting,
            self.icon_rect,
            &sizes,
        );
        self.scroll_offset = self.scroll_offset.clamp(0.0, self.layout.max_scroll);

        let win_w = self.layout.window_rect.w.ceil().max(1.0) as u32;
        let win_h = self.layout.window_rect.h.ceil().max(1.0) as u32;
        self.adapter
            .set_logical_size_and_scale(win_w, win_h, self.scale);

        self.component.set_vertical(self.layout.vertical);
        self.component
            .set_overflow_count(self.layout.overflow_count as i32);
        self.component.set_scroll_offset(self.scroll_offset);
        self.component.set_panel_width(self.layout.panel_rect.w);
        self.component.set_panel_height(self.layout.panel_rect.h);
        self.component.set_card_width(self.layout.uniform_card_w);
        self.component.set_card_height(self.layout.uniform_card_h);

        self.push_model_only();
    }

    fn push_model_only(&mut self) {
        let icons = self.component.global::<Icons>();
        let app_icons = self.component.global::<AppIcons>();
        let icon = crate::dock::real_app_icon_with_overrides(
            &app_icons,
            &self.data_dirs,
            &self.icon_overrides,
            &self.app_id,
            &self.icon_name,
        );
        let (glyph, color_a, color_b) = app_tile_style(&icons, &self.app_id, &self.app_title, &[]);

        let model: Vec<DockPreviewItem> = self
            .items
            .iter()
            .take(MAX_PREVIEW_THUMBS)
            .zip(self.layout.cards.iter())
            .map(|(item, card)| {
                let title = if !item.title.is_empty() {
                    item.title.as_str()
                } else if !self.app_title.is_empty() {
                    self.app_title.as_str()
                } else {
                    item.app_id.as_str()
                };
                let thumb = self.thumbs.get(&item.window_id).cloned().unwrap_or_default();
                DockPreviewItem {
                    window_id: item.window_id as i32,
                    title: SharedString::from(title),
                    icon: icon.clone(),
                    glyph: glyph.clone(),
                    color_a,
                    color_b,
                    thumb,
                    thumb_w: card.thumb_w,
                    thumb_h: card.thumb_h,
                    card_w: card.card_w,
                    card_h: card.card_h,
                    minimized: item.minimized,
                    focused: item.focused,
                    other_workspace: item.workspace != self.active_workspace && item.workspace > 0,
                    workspace: item.workspace as i32,
                }
            })
            .collect();

        let same_windows = self.model.row_count() == model.len()
            && model.iter().enumerate().all(|(i, it)| self.model.row_data(i).is_some_and(|old| old.window_id == it.window_id));
        if same_windows {
            for (i, it) in model.into_iter().enumerate() {
                if self.model.row_data(i).as_ref() != Some(&it) {
                    self.model.set_row_data(i, it);
                }
            }
        } else {
            self.model.set_vec(model);
        }
        self.adapter.request_redraw_now();
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        let pos = LogicalPosition::new(local_x / crate::elements(), local_y / crate::elements());
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&mut self) {
        if self.pointer_inside.replace(false) {
            self.component.set_hovered_index(-1);
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
            if self.hovered_window_id.is_some() {
                self.raw_actions
                    .borrow_mut()
                    .push(RawPreviewAction::Hover(-1));
            }
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    /// Scrolls the preview row/column with mouse wheel or touchpad scroll when overflowing.
    /// Returns `true` if `scroll_offset` changed.
    pub fn on_pointer_scroll(&mut self, delta_x: f32, delta_y: f32) -> bool {
        if !self.open || self.layout.max_scroll <= 0.5 {
            return false;
        }
        // Standard vertical mouse wheel (delta_y) scrolls both horizontal and vertical strips.
        let primary_delta = if self.layout.vertical {
            delta_y
        } else if delta_x.abs() > delta_y.abs() {
            delta_x
        } else {
            delta_y
        };
        if primary_delta.abs() < 1e-4 {
            return false;
        }
        let step = if primary_delta.abs() <= 2.0 {
            primary_delta.signum() * SCROLL_STEP_PX
        } else {
            primary_delta * 2.5
        };
        let next = (self.scroll_offset - step).clamp(0.0, self.layout.max_scroll);
        if (next - self.scroll_offset).abs() > 0.25 {
            self.scroll_offset = next;
            self.component.set_scroll_offset(self.scroll_offset);
            self.adapter.request_redraw_now();
            true
        } else {
            false
        }
    }

    /// Drains queued user actions (`ActivateWindow`, `CloseWindow`, `HoverChanged`).
    pub fn take_actions(&mut self) -> Vec<DockPreviewAction> {
        let raw = std::mem::take(&mut *self.raw_actions.borrow_mut());
        let mut out = Vec::with_capacity(raw.len());
        for act in raw {
            match act {
                RawPreviewAction::Activate(idx) => {
                    if let Some(it) = self.items.get(idx) {
                        out.push(DockPreviewAction::ActivateWindow(it.window_id));
                    }
                }
                RawPreviewAction::Close(idx) => {
                    if let Some(it) = self.items.get(idx) {
                        out.push(DockPreviewAction::CloseWindow(it.window_id));
                    }
                }
                RawPreviewAction::Hover(idx) => {
                    let wid = if idx >= 0 {
                        self.items.get(idx as usize).map(|it| it.window_id)
                    } else {
                        None
                    };
                    if wid != self.hovered_window_id {
                        self.hovered_window_id = wid;
                        out.push(DockPreviewAction::HoverChanged(wid));
                    }
                }
            }
        }
        out
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        let (phys_w, phys_h) = self.adapter.physical_size();
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != pixel_count {
            self.sw_buf.clear();
            self.sw_buf
                .resize(pixel_count, PremultipliedRgbaColor::default());
        }
        let damage = self
            .adapter
            .render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;

        self.sw_rgba.clear();
        self.sw_rgba.reserve(pixel_count * 4);
        for px in &self.sw_buf {
            self.sw_rgba.push(px.red);
            self.sw_rgba.push(px.green);
            self.sw_rgba.push(px.blue);
            self.sw_rgba.push(px.alpha);
        }
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::{dock_icon_rect, dock_resting_rect};
    use crate::platform::update_timers_and_animations;

    fn win(id: u64, title: &str, ws: u32, minimized: bool, size: (f32, f32)) -> DockPreviewWindowInput {
        DockPreviewWindowInput {
            window_id: id,
            app_id: "favor-terminal".into(),
            title: title.into(),
            workspace: ws,
            minimized,
            focused: id == 10,
            size,
            thumb: None,
        }
    }

    #[test]
    fn layout_centers_over_icon_clamps_screen_edges_and_stacks_vertically() {
        let out_w = 1440.0;
        let out_h = 900.0;

        // 1. Bottom dock, center icon (index 3 of 7): panel centered horizontally over icon.
        let rest_b = dock_resting_rect(out_w, out_h, DockPosition::Bottom, 44, 7);
        let icon_mid = dock_icon_rect(out_w, out_h, DockPosition::Bottom, 44, 7, 3);
        let l_mid = compute_dock_preview_layout(
            out_w,
            out_h,
            DockPosition::Bottom,
            rest_b,
            icon_mid,
            &[(1200.0, 800.0), (800.0, 800.0)],
        );
        assert!(!l_mid.vertical);
        assert_eq!(l_mid.cards.len(), 2);
        // Aspect ratio preserved: wide window card > square window card.
        assert!(l_mid.cards[0].thumb_w > l_mid.cards[1].thumb_w);
        assert!((l_mid.cards[0].thumb_h - THUMB_TARGET_H).abs() < 1.0);
        let panel_cx = l_mid.panel_rect.x + l_mid.panel_rect.w * 0.5;
        let icon_cx = icon_mid.x + icon_mid.w * 0.5;
        assert!((panel_cx - icon_cx).abs() <= 1.0, "panel must center on icon");
        assert!(l_mid.panel_rect.bottom() < rest_b.y, "panel must sit above bottom dock");

        // 2. Bottom dock near left edge: clamped inside [SCREEN_MARGIN, out_w - SCREEN_MARGIN].
        let icon_left_edge = RectF::new(16.0, rest_b.y + 10.0, 44.0, 44.0);
        let l_left = compute_dock_preview_layout(
            out_w,
            out_h,
            DockPosition::Bottom,
            rest_b,
            icon_left_edge,
            &[(1200.0, 800.0), (1200.0, 800.0), (1200.0, 800.0)],
        );
        assert!(l_left.panel_rect.x >= SCREEN_MARGIN);
        assert!(l_left.panel_rect.right() <= out_w - SCREEN_MARGIN);

        // 3. Bottom dock near right edge: clamped cleanly.
        let icon_right_edge = RectF::new(out_w - 60.0, rest_b.y + 10.0, 44.0, 44.0);
        let l_right = compute_dock_preview_layout(
            out_w,
            out_h,
            DockPosition::Bottom,
            rest_b,
            icon_right_edge,
            &[(1200.0, 800.0), (1200.0, 800.0), (1200.0, 800.0)],
        );
        assert!(l_right.panel_rect.x >= SCREEN_MARGIN);
        assert!(l_right.panel_rect.right() <= out_w - SCREEN_MARGIN);

        // 4. Vertical Left dock: column layout positioned to the right of the dock.
        let rest_l = dock_resting_rect(out_w, out_h, DockPosition::Left, 44, 7);
        let icon_l = dock_icon_rect(out_w, out_h, DockPosition::Left, 44, 7, 2);
        let l_vert_l = compute_dock_preview_layout(
            out_w,
            out_h,
            DockPosition::Left,
            rest_l,
            icon_l,
            &[(1280.0, 800.0), (900.0, 700.0)],
        );
        assert!(l_vert_l.vertical);
        assert!(l_vert_l.panel_rect.x > rest_l.right());
        assert!(l_vert_l.panel_rect.y >= TOP_BAR_CLEARANCE);
        assert!(l_vert_l.panel_rect.bottom() <= out_h - SCREEN_MARGIN);

        // 5. Vertical Right dock: column layout positioned to the left of the dock.
        let rest_r = dock_resting_rect(out_w, out_h, DockPosition::Right, 44, 7);
        let icon_r = dock_icon_rect(out_w, out_h, DockPosition::Right, 44, 7, 2);
        let l_vert_r = compute_dock_preview_layout(
            out_w,
            out_h,
            DockPosition::Right,
            rest_r,
            icon_r,
            &[(1280.0, 800.0), (900.0, 700.0)],
        );
        assert!(l_vert_r.vertical);
        assert!(l_vert_r.panel_rect.right() < rest_r.x);
    }

    #[test]
    fn layout_caps_at_eight_with_overflow_and_shrinks_down_to_100px() {
        let out_w = 1280.0;
        let out_h = 800.0;
        let rest = dock_resting_rect(out_w, out_h, DockPosition::Bottom, 44, 7);
        let icon = dock_icon_rect(out_w, out_h, DockPosition::Bottom, 44, 7, 3);
        let sizes = vec![(1280.0, 800.0); 11];

        let layout = compute_dock_preview_layout(out_w, out_h, DockPosition::Bottom, rest, icon, &sizes);
        assert_eq!(layout.cards.len(), MAX_PREVIEW_THUMBS);
        assert_eq!(layout.overflow_count, 3);
        assert!(layout.cards[0].thumb_h >= THUMB_MIN_H - 0.5);
        assert!(layout.cards[0].thumb_h < THUMB_TARGET_H);
        assert!(layout.panel_rect.w <= out_w - 2.0 * SCREEN_MARGIN + 0.5);
        // On 1280 px with 8 wide cards + "+3", scrolling is enabled.
        assert!(layout.max_scroll > 0.0);
    }

    #[test]
    fn hover_state_machine_handles_show_delay_hide_delay_and_instant_slide() {
        let mut st = DockPreviewHoverState::new();
        let t0 = Duration::from_millis(1000);

        // Hover running app A -> waits 350 ms before showing.
        assert_eq!(st.on_dock_hover(Some("app-a"), t0, true), PreviewHoverAction::None);
        assert_eq!(st.open_app(), None);
        assert_eq!(st.tick(t0 + Duration::from_millis(349)), PreviewHoverAction::None);
        assert_eq!(
            st.tick(t0 + Duration::from_millis(350)),
            PreviewHoverAction::ShowImmediate("app-a".into())
        );
        assert_eq!(st.open_app(), Some("app-a"));

        // Slide onto running app B while preview is open -> immediate switch (0 ms delay).
        let t1 = t0 + Duration::from_millis(400);
        assert_eq!(
            st.on_dock_hover(Some("app-b"), t1, true),
            PreviewHoverAction::ShowImmediate("app-b".into())
        );
        assert_eq!(st.open_app(), Some("app-b"));

        // Leave dock icon -> starts 250 ms hide grace delay.
        let t2 = t1 + Duration::from_millis(50);
        assert_eq!(st.on_dock_hover(None, t2, true), PreviewHoverAction::None);
        assert_eq!(st.tick(t2 + Duration::from_millis(200)), PreviewHoverAction::None);

        // Enter preview popover before 250 ms expires -> cancels hide!
        st.on_preview_enter();
        assert_eq!(st.tick(t2 + Duration::from_millis(500)), PreviewHoverAction::None);
        assert_eq!(st.open_app(), Some("app-b"));

        // Leave preview popover -> hides after 250 ms grace delay.
        let t3 = t2 + Duration::from_millis(600);
        st.on_preview_leave(None, t3);
        assert_eq!(st.tick(t3 + Duration::from_millis(249)), PreviewHoverAction::None);
        assert_eq!(
            st.tick(t3 + Duration::from_millis(250)),
            PreviewHoverAction::HideImmediate
        );
        assert_eq!(st.open_app(), None);
    }

    #[test]
    fn layer_handles_click_activate_close_button_middle_click_and_hover_peek() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut layer = DockPreviewLayer::new_software(
            1440,
            900,
            1.0,
            Path::new("/nonexistent"),
            &settings,
        )
        .expect("create DockPreviewLayer");

        let rest = dock_resting_rect(1440.0, 900.0, DockPosition::Bottom, 44, 7);
        let icon = dock_icon_rect(1440.0, 900.0, DockPosition::Bottom, 44, 7, 3);
        assert!(layer.open(
            "favor-terminal",
            "Терминал",
            "favor-terminal",
            vec![
                win(10, "Terminal A", 1, false, (1000.0, 625.0)),
                win(20, "Terminal B", 2, true, (1000.0, 625.0)),
            ],
            1,
            DockPosition::Bottom,
            rest,
            icon,
        ));

        update_timers_and_animations();
        assert!(layer.render_software_if_needed().is_some());
        update_timers_and_animations();
        assert!(layer.render_software_if_needed().is_none());

        let c0 = layer.layout().cards[0].clone();
        let c1 = layer.layout().cards[1].clone();
        let card0_x = SHADOW_PAD_X + PANEL_PAD;
        let card0_y = SHADOW_PAD_TOP + PANEL_PAD;
        let card1_x = card0_x + c0.card_w + CARD_GAP;

        // Hover card 0 -> emits HoverChanged(Some(10)).
        layer.on_pointer_motion(card0_x + c0.card_w * 0.5, card0_y + c0.card_h * 0.6);
        assert_eq!(
            layer.take_actions(),
            vec![DockPreviewAction::HoverChanged(Some(10))]
        );

        // Left-click card 0 body -> ActivateWindow(10).
        layer.on_pointer_button(0x110, true);
        layer.on_pointer_button(0x110, false);
        assert_eq!(
            layer.take_actions(),
            vec![DockPreviewAction::ActivateWindow(10)]
        );

        // Middle-click card 1 body -> CloseWindow(20).
        layer.on_pointer_motion(card1_x + c1.card_w * 0.5, card0_y + c1.card_h * 0.6);
        let _ = layer.take_actions();
        layer.on_pointer_button(0x112, true);
        layer.on_pointer_button(0x112, false);
        assert_eq!(
            layer.take_actions(),
            vec![DockPreviewAction::CloseWindow(20)]
        );

        // Hover & click the top-right close button (✕) on card 1 -> CloseWindow(20) without ActivateWindow.
        let close_x = card1_x + c1.card_w - CARD_PAD - 10.0;
        let close_y = card0_y + CARD_PAD + 12.0;
        layer.on_pointer_motion(close_x, close_y);
        let _ = layer.take_actions();
        layer.on_pointer_button(0x110, true);
        layer.on_pointer_button(0x110, false);
        assert_eq!(
            layer.take_actions(),
            vec![DockPreviewAction::CloseWindow(20)]
        );

        // Leaving clears hovered window (ends Aero Peek).
        layer.on_pointer_leave();
        assert_eq!(
            layer.take_actions(),
            vec![DockPreviewAction::HoverChanged(None)]
        );
    }
}
