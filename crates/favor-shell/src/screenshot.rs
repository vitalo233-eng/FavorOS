//! Interactive GNOME-style Screenshot & Screen Recording overlay layer (`ScreenshotLayer`),
//! including region frame geometry, resize handle hit-testing, logical-to-physical cropping,
//! window picker layout, and bottom pill positioning.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{Color, ComponentHandle, Image, LogicalPosition, ModelRc, SharedString, VecModel};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::apps;
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::overview::{arrange as arrange_windows, Rect as LayoutRect, RgbaThumb};
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{Icons, ScreenshotMonitor, ScreenshotWindow, ScreenshotWindowItem, Theme};

/// Smooth fade-in / fade-out animation duration for the Screenshot UI (~150 ms).
pub const SCREENSHOT_UI_ANIM_DURATION: Duration = Duration::from_millis(150);

/// Duration of the white capture flash overlay (~120 ms).
pub const SCREENSHOT_FLASH_DURATION: Duration = Duration::from_millis(120);

/// Minimum logical width/height for an interactive region selection.
pub const MIN_REGION_SIZE: f32 = 24.0;

/// Hit-test radius in logical pixels around corner and edge resize handles.
pub const HANDLE_HIT_RADIUS: f32 = 14.0;

/// Space reserved at the bottom of the screen for the floating control pill.
pub const PILL_RESERVED_BOTTOM: f32 = 132.0;

/// Capture mode in the Screenshot UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Region = 0,
    Screen = 1,
    Window = 2,
}

impl CaptureMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Screen,
            2 => Self::Window,
            _ => Self::Region,
        }
    }
}

/// Capture type in the Screenshot UI (still image vs video recording).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    Screenshot = 0,
    Record = 1,
}

impl CaptureKind {
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Record,
            _ => Self::Screenshot,
        }
    }
}

/// Interactive handle or drag mode for the region selection box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionDragKind {
    Move,
    New,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// Cursor shape hint corresponding to a region handle or hover position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotCursor {
    Default,
    Crosshair,
    Move,
    NwseResize,
    NeswResize,
    NsResize,
    EwResize,
}

/// Window metadata passed into `ScreenshotLayer::sync_windows` for Window-pick mode.
#[derive(Debug, Clone)]
pub struct ScreenshotWindowInput {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub size: (f32, f32),
    pub thumb: Option<RgbaThumb>,
}

/// Actions emitted by `ScreenshotLayer` back to the compositor.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenshotAction {
    Capture {
        mode: CaptureMode,
        kind: CaptureKind,
        region: RectF,
        window_id: Option<u64>,
        show_pointer: bool,
    },
    Cancel,
    /// For pictures or for videos: each remembers its own.
    ShowPointerChanged(CaptureKind, bool),
    RegionChanged(RectF),
    ModeChanged(CaptureMode),
    KindChanged(CaptureKind),
    /// Capture another monitor (its place in the list given to `set_monitors`).
    MonitorSelected(usize),
}

/// Computes a balanced default selection rectangle centered on the screen (~50% × 50%).
pub fn default_region_for_output(output_w: f32, output_h: f32) -> RectF {
    let ow = output_w.max(MIN_REGION_SIZE);
    let oh = output_h.max(MIN_REGION_SIZE);
    let w = (ow * 0.50).clamp(MIN_REGION_SIZE, ow);
    let h = (oh * 0.48).clamp(MIN_REGION_SIZE, (oh - PILL_RESERVED_BOTTOM).max(MIN_REGION_SIZE));
    let x = ((ow - w) * 0.5).round();
    let y = (((oh - PILL_RESERVED_BOTTOM).max(h) - h) * 0.5).max(16.0).round();
    clamp_region_to_bounds(RectF::new(x, y, w.round(), h.round()), ow, oh)
}

/// Clamps `rect` to fit strictly inside `[0, output_w] × [0, output_h]` while enforcing
/// [`MIN_REGION_SIZE`].
pub fn clamp_region_to_bounds(rect: RectF, output_w: f32, output_h: f32) -> RectF {
    let ow = output_w.max(MIN_REGION_SIZE);
    let oh = output_h.max(MIN_REGION_SIZE);
    let w = rect.w.clamp(MIN_REGION_SIZE, ow);
    let h = rect.h.clamp(MIN_REGION_SIZE, oh);
    let x = rect.x.clamp(0.0, (ow - w).max(0.0));
    let y = rect.y.clamp(0.0, (oh - h).max(0.0));
    RectF::new(x.round(), y.round(), w.round(), h.round())
}

/// Hit-tests `(x, y)` against the 8 corner/edge handles, interior move zone, or outside new-drag.
pub fn hit_test_region_handle(rect: RectF, x: f32, y: f32) -> RegionDragKind {
    let r = HANDLE_HIT_RADIUS;
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.w;
    let y1 = rect.y + rect.h;

    let near_left = (x - x0).abs() <= r;
    let near_right = (x - x1).abs() <= r;
    let near_top = (y - y0).abs() <= r;
    let near_bottom = (y - y1).abs() <= r;
    let within_x = x >= x0 - r && x <= x1 + r;
    let within_y = y >= y0 - r && y <= y1 + r;

    // Corners take precedence over edges.
    if near_left && near_top {
        return RegionDragKind::TopLeft;
    }
    if near_right && near_top {
        return RegionDragKind::TopRight;
    }
    if near_left && near_bottom {
        return RegionDragKind::BottomLeft;
    }
    if near_right && near_bottom {
        return RegionDragKind::BottomRight;
    }

    if near_top && within_x {
        return RegionDragKind::Top;
    }
    if near_bottom && within_x {
        return RegionDragKind::Bottom;
    }
    if near_left && within_y {
        return RegionDragKind::Left;
    }
    if near_right && within_y {
        return RegionDragKind::Right;
    }

    if rect.contains(x, y) {
        RegionDragKind::Move
    } else {
        RegionDragKind::New
    }
}

/// Maps a region handle hit-test result to a cursor hint.
pub fn cursor_for_handle(kind: RegionDragKind) -> ScreenshotCursor {
    match kind {
        RegionDragKind::Move => ScreenshotCursor::Move,
        RegionDragKind::New => ScreenshotCursor::Crosshair,
        RegionDragKind::TopLeft | RegionDragKind::BottomRight => ScreenshotCursor::NwseResize,
        RegionDragKind::TopRight | RegionDragKind::BottomLeft => ScreenshotCursor::NeswResize,
        RegionDragKind::Top | RegionDragKind::Bottom => ScreenshotCursor::NsResize,
        RegionDragKind::Left | RegionDragKind::Right => ScreenshotCursor::EwResize,
    }
}

/// Updates the selection rectangle for an active drag from `start_rect` / `anchor` to `(cur_x, cur_y)`.
pub fn apply_region_drag(
    kind: RegionDragKind,
    start_rect: RectF,
    anchor: (f32, f32),
    cur: (f32, f32),
    output_w: f32,
    output_h: f32,
) -> RectF {
    let ow = output_w.max(MIN_REGION_SIZE);
    let oh = output_h.max(MIN_REGION_SIZE);
    let cx = cur.0.clamp(0.0, ow);
    let cy = cur.1.clamp(0.0, oh);
    let dx = cx - anchor.0;
    let dy = cy - anchor.1;

    match kind {
        RegionDragKind::Move => {
            let nx = (start_rect.x + dx).clamp(0.0, (ow - start_rect.w).max(0.0));
            let ny = (start_rect.y + dy).clamp(0.0, (oh - start_rect.h).max(0.0));
            RectF::new(nx.round(), ny.round(), start_rect.w.round(), start_rect.h.round())
        }
        RegionDragKind::New => {
            let ax = anchor.0.clamp(0.0, ow);
            let ay = anchor.1.clamp(0.0, oh);
            let x0 = ax.min(cx);
            let y0 = ay.min(cy);
            let x1 = ax.max(cx);
            let y1 = ay.max(cy);
            let w = (x1 - x0).max(MIN_REGION_SIZE);
            let h = (y1 - y0).max(MIN_REGION_SIZE);
            clamp_region_to_bounds(RectF::new(x0, y0, w, h), ow, oh)
        }
        _ => {
            let mut left = start_rect.x;
            let mut top = start_rect.y;
            let mut right = start_rect.x + start_rect.w;
            let mut bottom = start_rect.y + start_rect.h;

            if matches!(
                kind,
                RegionDragKind::Left | RegionDragKind::TopLeft | RegionDragKind::BottomLeft
            ) {
                left = (start_rect.x + dx).clamp(0.0, right - MIN_REGION_SIZE);
            }
            if matches!(
                kind,
                RegionDragKind::Right | RegionDragKind::TopRight | RegionDragKind::BottomRight
            ) {
                right = (start_rect.x + start_rect.w + dx).clamp(left + MIN_REGION_SIZE, ow);
            }
            if matches!(
                kind,
                RegionDragKind::Top | RegionDragKind::TopLeft | RegionDragKind::TopRight
            ) {
                top = (start_rect.y + dy).clamp(0.0, bottom - MIN_REGION_SIZE);
            }
            if matches!(
                kind,
                RegionDragKind::Bottom | RegionDragKind::BottomLeft | RegionDragKind::BottomRight
            ) {
                bottom = (start_rect.y + start_rect.h + dy).clamp(top + MIN_REGION_SIZE, oh);
            }

            RectF::new(
                left.round(),
                top.round(),
                (right - left).max(MIN_REGION_SIZE).round(),
                (bottom - top).max(MIN_REGION_SIZE).round(),
            )
        }
    }
}

/// Converts a logical selection rectangle to physical pixel coordinates `(x, y, w, h)` clamped
/// inside `(phys_w, phys_h)`.
pub fn logical_to_physical_crop(
    rect: RectF,
    scale: f64,
    phys_w: u32,
    phys_h: u32,
) -> (i32, i32, i32, i32) {
    let sc = if scale.is_finite() && scale > 0.1 {
        scale
    } else {
        1.0
    };
    let x0 = (f64::from(rect.x) * sc).round().clamp(0.0, f64::from(phys_w)) as i32;
    let y0 = (f64::from(rect.y) * sc).round().clamp(0.0, f64::from(phys_h)) as i32;
    let x1 = (f64::from(rect.x + rect.w) * sc)
        .round()
        .clamp(f64::from(x0), f64::from(phys_w)) as i32;
    let y1 = (f64::from(rect.y + rect.h) * sc)
        .round()
        .clamp(f64::from(y0), f64::from(phys_h)) as i32;
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// Computes the expected resting rectangle of the bottom floating control pill on an output.
pub fn compute_pill_rect(output_w: f32, output_h: f32, pill_w: f32, pill_h: f32) -> RectF {
    let pw = pill_w.clamp(320.0, (output_w - 24.0).max(320.0));
    let ph = pill_h.max(64.0);
    let x = ((output_w - pw) * 0.5).max(12.0).round();
    let y = (output_h - ph - 28.0).max(12.0).round();
    RectF::new(x, y, pw.round(), ph.round())
}

/// Computes the area used to lay out window previews in Window-pick mode (above the bottom pill).
pub fn window_picker_area(output_w: f32, output_h: f32) -> LayoutRect {
    let margin_x = (output_w * 0.06).clamp(32.0, 96.0);
    let top = 56.0_f32;
    let bottom = PILL_RESERVED_BOTTOM + 24.0;
    let w = (output_w - 2.0 * margin_x).max(200.0);
    let h = (output_h - top - bottom).max(160.0);
    LayoutRect::new(margin_x, top, w, h)
}

/// Lays out open windows into scaled preview cards for Window-pick mode.
pub fn arrange_picker_windows(
    sizes: &[(f32, f32)],
    output_w: f32,
    output_h: f32,
) -> Vec<LayoutRect> {
    let area = window_picker_area(output_w, output_h);
    let raw = arrange_windows(sizes, area, 44.0);
    // Leave 36 px below each card for the title pill so cards never overlap their labels.
    raw.into_iter()
        .map(|r| {
            let h = (r.h - 24.0).max(60.0);
            LayoutRect::new(r.x, r.y, r.w, h)
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct ActiveRegionDrag {
    kind: RegionDragKind,
    start_rect: RectF,
    anchor: (f32, f32),
}

fn pointer_choices(settings: &Settings) -> [bool; 2] {
    [settings.screenshot.show_pointer, settings.screenshot.record_pointer]
}

/// Embedded Slint `ScreenshotWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct ScreenshotLayer {
    component: ScreenshotWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<ScreenshotAction>>>,
    mode: Rc<Cell<CaptureMode>>,
    kind: Rc<Cell<CaptureKind>>,
    /// The pointer is seen in pictures, in videos.
    show_pointer: Rc<Cell<[bool; 2]>>,
    region: Rc<Cell<RectF>>,
    selected_window_id: Rc<Cell<Option<u64>>>,
    window_rects: HashMap<u64, LayoutRect>,
    window_ids_order: Vec<u64>,
    data_dirs: Vec<PathBuf>,
    icon_cache: HashMap<String, Image>,
    open: bool,
    output_w: f32,
    output_h: f32,
    scale: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    region_drag: Option<ActiveRegionDrag>,
    /// (monitor the overlay is on, how many there are).
    monitors: (usize, usize),
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl ScreenshotLayer {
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
        let ow = output_w.max(1);
        let oh = output_h.max(1);
        let sc = sanitize_scale(scale);
        let pw = ((ow as f32) * sc).round().max(1.0) as u32;
        let ph = ((oh as f32) * sc).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, sc)?;
        Self::finish_init(adapter, ow, oh, sc, favor_root, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let ow = output_w.max(1);
        let oh = output_h.max(1);
        let sc = sanitize_scale(scale);
        let adapter =
            LayerWindowAdapter::new_software(ow, oh, sc, RepaintBufferType::ReusedBuffer);
        Self::finish_init(adapter, ow, oh, sc, favor_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), ScreenshotWindow::new)
            .map_err(|e| format!("ScreenshotWindow::new failed: {e}"))?;

        let actions = Rc::new(RefCell::new(Vec::new()));
        let mode = Rc::new(Cell::new(CaptureMode::Region));
        let kind = Rc::new(Cell::new(CaptureKind::Screenshot));
        let show_pointer = Rc::new(Cell::new(pointer_choices(settings)));
        let initial_region = settings
            .screenshot
            .last_region
            .map(|[x, y, w, h]| {
                clamp_region_to_bounds(
                    RectF::new(x as f32, y as f32, w as f32, h as f32),
                    output_w as f32,
                    output_h as f32,
                )
            })
            .unwrap_or_else(|| default_region_for_output(output_w as f32, output_h as f32));
        let region = Rc::new(Cell::new(initial_region));
        let selected_window_id = Rc::new(Cell::new(None::<u64>));

        {
            let q = actions.clone();
            let mode_c = mode.clone();
            let weak = component.as_weak();
            component.on_mode_selected(move |m| {
                let next = CaptureMode::from_i32(m);
                mode_c.set(next);
                if let Some(ui) = weak.upgrade() {
                    ui.set_mode(next as i32);
                }
                q.borrow_mut().push(ScreenshotAction::ModeChanged(next));
            });
        }
        {
            let q = actions.clone();
            let kind_c = kind.clone();
            let sp = show_pointer.clone();
            let weak = component.as_weak();
            component.on_kind_selected(move |k| {
                let next = CaptureKind::from_i32(k);
                kind_c.set(next);
                if let Some(ui) = weak.upgrade() {
                    ui.set_capture_kind(next as i32);
                    ui.set_show_pointer(sp.get()[next as usize]);
                }
                q.borrow_mut().push(ScreenshotAction::KindChanged(next));
            });
        }
        {
            let q = actions.clone();
            let sp = show_pointer.clone();
            let kind_c = kind.clone();
            let weak = component.as_weak();
            component.on_toggle_pointer(move || {
                let kind = kind_c.get();
                let mut both = sp.get();
                let next = !both[kind as usize];
                both[kind as usize] = next;
                sp.set(both);
                if let Some(ui) = weak.upgrade() {
                    ui.set_show_pointer(next);
                }
                q.borrow_mut()
                    .push(ScreenshotAction::ShowPointerChanged(kind, next));
            });
        }
        {
            let q = actions.clone();
            let mode_c = mode.clone();
            let kind_c = kind.clone();
            let sp_c = show_pointer.clone();
            let reg_c = region.clone();
            let win_c = selected_window_id.clone();
            component.on_capture(move || {
                q.borrow_mut().push(ScreenshotAction::Capture {
                    mode: mode_c.get(),
                    kind: kind_c.get(),
                    region: reg_c.get(),
                    window_id: win_c.get(),
                    show_pointer: sp_c.get()[kind_c.get() as usize],
                });
            });
        }
        {
            let q = actions.clone();
            component.on_monitor_selected(move |i| {
                q.borrow_mut().push(ScreenshotAction::MonitorSelected(i.max(0) as usize));
            });
        }
        {
            let q = actions.clone();
            component.on_cancel(move || {
                q.borrow_mut().push(ScreenshotAction::Cancel);
            });
        }
        {
            let win_c = selected_window_id.clone();
            let weak = component.as_weak();
            component.on_select_window(move |id| {
                if id >= 0 {
                    win_c.set(Some(id as u64));
                    if let Some(ui) = weak.upgrade() {
                        ui.set_selected_window_id(id);
                    }
                }
            });
        }

        component
            .show()
            .map_err(|e| format!("ScreenshotWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(output_w, output_h, scale);

        let data_dirs = apps::data_dirs(&favor_root.join("flatpak"));
        let mut layer = Self {
            component,
            adapter,
            actions,
            mode,
            kind,
            show_pointer,
            region,
            selected_window_id,
            window_rects: HashMap::new(),
            window_ids_order: Vec::new(),
            data_dirs,
            icon_cache: HashMap::new(),
            open: false,
            output_w: output_w as f32,
            output_h: output_h as f32,
            scale,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            region_drag: None,
            monitors: (0, 1),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        layer.sync_region_to_ui();
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn mode(&self) -> CaptureMode {
        self.mode.get()
    }

    pub fn capture_kind(&self) -> CaptureKind {
        self.kind.get()
    }

    pub fn show_pointer(&self) -> bool {
        self.show_pointer.get()[self.kind.get() as usize]
    }

    pub fn region(&self) -> RectF {
        self.region.get()
    }

    pub fn selected_window_id(&self) -> Option<u64> {
        self.selected_window_id.get()
    }

    pub fn window_rect(&self, window_id: u64) -> Option<LayoutRect> {
        self.window_rects.get(&window_id).copied()
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn pill_rect(&self) -> RectF {
        let px = self.component.get_pill_x();
        let py = self.component.get_pill_y();
        let pw = self.component.get_pill_w();
        let ph = self.component.get_pill_h();
        if pw > 100.0 && ph > 30.0 {
            RectF::new(px, py, pw, ph)
        } else {
            compute_pill_rect(self.output_w, self.output_h, 640.0, 80.0)
        }
    }

    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );
        self.show_pointer.set(pointer_choices(settings));
        self.component.set_show_pointer(self.show_pointer());
        if let Some([x, y, w, h]) = settings.screenshot.last_region {
            let clamped = clamp_region_to_bounds(
                RectF::new(x as f32, y as f32, w as f32, h as f32),
                self.output_w,
                self.output_h,
            );
            self.region.set(clamped);
            self.sync_region_to_ui();
        }
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn resize(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let ow = output_w.max(1);
        let oh = output_h.max(1);
        let sc = sanitize_scale(scale);
        let changed = self.adapter.set_logical_size_and_scale(ow, oh, sc);
        self.output_w = ow as f32;
        self.output_h = oh as f32;
        self.scale = self.adapter.scale_factor();
        let clamped = clamp_region_to_bounds(self.region.get(), self.output_w, self.output_h);
        self.region.set(clamped);
        self.sync_region_to_ui();
        changed
    }

    /// Opens the Screenshot UI overlay in `initial_mode` and `initial_kind`.
    pub fn open(
        &mut self,
        initial_mode: CaptureMode,
        initial_kind: CaptureKind,
        screen_label: &str,
        saved_region: Option<[i32; 4]>,
    ) {
        self.open = true;
        self.region_drag = None;
        self.actions.borrow_mut().clear();
        self.mode.set(initial_mode);
        self.kind.set(initial_kind);
        self.component.set_mode(initial_mode as i32);
        self.component.set_capture_kind(initial_kind as i32);
        self.component.set_show_pointer(self.show_pointer());
        self.component
            .set_screen_label(SharedString::from(screen_label));
        self.component.set_screen_selected(true);
        if let Some([x, y, w, h]) = saved_region {
            let clamped = clamp_region_to_bounds(
                RectF::new(x as f32, y as f32, w as f32, h as f32),
                self.output_w,
                self.output_h,
            );
            self.region.set(clamped);
        } else {
            let clamped = clamp_region_to_bounds(self.region.get(), self.output_w, self.output_h);
            self.region.set(clamped);
        }
        self.sync_region_to_ui();
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.region_drag = None;
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    pub fn set_progress(&mut self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        if (self.component.get_progress() - p).abs() > 0.002 {
            self.component.set_progress(p);
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_screen_label(&mut self, label: &str, selected: bool) {
        let mut changed = false;
        if self.component.get_screen_label().as_str() != label {
            self.component.set_screen_label(SharedString::from(label));
            changed = true;
        }
        if self.component.get_screen_selected() != selected {
            self.component.set_screen_selected(selected);
            changed = true;
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Connected monitors as (number, name) and which of them the overlay is on.
    pub fn set_monitors(&mut self, monitors: &[(i32, String)], active: usize) {
        self.monitors = (active, monitors.len());
        let items: Vec<ScreenshotMonitor> = monitors
            .iter()
            .enumerate()
            .map(|(i, (number, name))| ScreenshotMonitor { number: *number, name: name.into(), active: i == active })
            .collect();
        self.component.set_monitors(ModelRc::new(VecModel::from(items)));
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_mode(&mut self, mode: CaptureMode) {
        self.mode.set(mode);
        self.component.set_mode(mode as i32);
        self.region_drag = None;
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_capture_kind(&mut self, kind: CaptureKind) {
        self.kind.set(kind);
        self.component.set_capture_kind(kind as i32);
        self.component.set_show_pointer(self.show_pointer());
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    pub fn set_region(&mut self, rect: RectF) {
        let clamped = clamp_region_to_bounds(rect, self.output_w, self.output_h);
        self.region.set(clamped);
        self.sync_region_to_ui();
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Controls whether Window-pick cards render their Slint thumbnail/fallback content directly.
    pub fn set_draw_window_content(&mut self, draw: bool) {
        if self.component.get_draw_window_content() != draw {
            self.component.set_draw_window_content(draw);
            if self.open {
                self.adapter.request_redraw_now();
            }
        }
    }

    /// Updates arranged window cards for Window-pick mode.
    pub fn sync_windows(&mut self, windows: &[ScreenshotWindowInput], preferred_id: Option<u64>) {
        let sizes: Vec<(f32, f32)> = windows.iter().map(|w| w.size).collect();
        let rects = arrange_picker_windows(&sizes, self.output_w, self.output_h);
        let icons = self.component.global::<Icons>();

        self.window_rects.clear();
        self.window_ids_order.clear();
        let mut items = Vec::with_capacity(windows.len());

        for (win, r) in windows.iter().zip(rects) {
            self.window_rects.insert(win.id, r);
            self.window_ids_order.push(win.id);

            let icon = if !win.app_id.is_empty() {
                if let Some(cached) = self.icon_cache.get(&win.app_id) {
                    cached.clone()
                } else {
                    let loaded = apps::find_icon(&self.data_dirs, &win.app_id)
                        .and_then(|p| Image::load_from_path(&p).ok())
                        .unwrap_or_default();
                    if self.icon_cache.len() >= 128 {
                        self.icon_cache.clear();
                    }
                    self.icon_cache.insert(win.app_id.clone(), loaded.clone());
                    loaded
                }
            } else {
                Image::default()
            };

            let (glyph, color_a, color_b) = window_fallback_style(&win.app_id, &icons);
            let thumb = win
                .thumb
                .as_ref()
                .map(|t| {
                    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                        &t.rgba, t.width, t.height,
                    );
                    Image::from_rgba8(buf)
                })
                .unwrap_or_default();

            items.push(ScreenshotWindowItem {
                id: win.id as i32,
                title: SharedString::from(win.title.as_str()),
                glyph,
                icon,
                color_a,
                color_b,
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
                thumb,
            });
        }

        // Preserve current selection if still open; otherwise pick preferred/first window.
        let cur_valid = self
            .selected_window_id
            .get()
            .filter(|id| self.window_rects.contains_key(id));
        let chosen = cur_valid
            .or_else(|| preferred_id.filter(|id| self.window_rects.contains_key(id)))
            .or_else(|| self.window_ids_order.first().copied());
        self.selected_window_id.set(chosen);
        self.component
            .set_selected_window_id(chosen.map(|id| id as i32).unwrap_or(-1));
        self.component
            .set_windows(ModelRc::new(VecModel::from(items)));
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    fn sync_region_to_ui(&self) {
        let r = self.region.get();
        let phys_w = (self.output_w * self.scale).round().max(1.0) as u32;
        let phys_h = (self.output_h * self.scale).round().max(1.0) as u32;
        let (_, _, cw, ch) = logical_to_physical_crop(r, f64::from(self.scale), phys_w, phys_h);
        self.component.set_sel_x(r.x);
        self.component.set_sel_y(r.y);
        self.component.set_sel_w(r.w);
        self.component.set_sel_h(r.h);
        self.component
            .set_size_label(SharedString::from(format!("{cw} × {ch}")));
    }

    /// Returns the cursor shape to show at output-local logical coordinates `(local_x, local_y)`.
    pub fn cursor_at(&self, local_x: f32, local_y: f32) -> ScreenshotCursor {
        if !self.open {
            return ScreenshotCursor::Default;
        }
        if let Some(drag) = self.region_drag {
            return cursor_for_handle(drag.kind);
        }
        if self.pill_rect().contains(local_x, local_y) {
            return ScreenshotCursor::Default;
        }
        if self.mode.get() == CaptureMode::Region {
            cursor_for_handle(hit_test_region_handle(self.region.get(), local_x, local_y))
        } else {
            ScreenshotCursor::Default
        }
    }

    /// Returns the cursor shape at the last pointer position delivered to this layer.
    pub fn cursor_at_last_pointer(&self) -> ScreenshotCursor {
        let p = self.last_pointer.get();
        self.cursor_at(p.x, p.y)
    }

    pub fn is_dragging_region(&self) -> bool {
        self.open && self.region_drag.is_some()
    }

    pub fn on_pointer_motion(&mut self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);

        if let Some(drag) = self.region_drag {
            let updated = apply_region_drag(
                drag.kind,
                drag.start_rect,
                drag.anchor,
                (local_x, local_y),
                self.output_w,
                self.output_h,
            );
            self.region.set(updated);
            self.sync_region_to_ui();
            self.adapter.request_redraw_now();
            return;
        }

        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&mut self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool) {
        if !self.open {
            return;
        }
        let pos = self.last_pointer.get();
        let on_pill = self.pill_rect().contains(pos.x, pos.y);

        // Right-click outside the pill cancels the overlay.
        if evdev_button == 0x111 && pressed && !on_pill {
            self.region_drag = None;
            self.actions.borrow_mut().push(ScreenshotAction::Cancel);
            return;
        }

        if evdev_button == 0x110 {
            if pressed && !on_pill {
                match self.mode.get() {
                    CaptureMode::Region => {
                        let start_rect = self.region.get();
                        let kind = hit_test_region_handle(start_rect, pos.x, pos.y);
                        self.region_drag = Some(ActiveRegionDrag {
                            kind,
                            start_rect,
                            anchor: (pos.x, pos.y),
                        });
                        if kind == RegionDragKind::New {
                            let updated = apply_region_drag(
                                kind,
                                start_rect,
                                (pos.x, pos.y),
                                (pos.x, pos.y),
                                self.output_w,
                                self.output_h,
                            );
                            self.region.set(updated);
                            self.sync_region_to_ui();
                        }
                        self.adapter.request_redraw_now();
                        return;
                    }
                    CaptureMode::Screen | CaptureMode::Window => {
                        // Let Slint TouchArea on window cards handle selection; clicking empty
                        // space keeps the overlay open.
                    }
                }
            } else if !pressed && self.region_drag.is_some() {
                self.region_drag = None;
                let final_rect = self.region.get();
                self.actions
                    .borrow_mut()
                    .push(ScreenshotAction::RegionChanged(final_rect));
                self.adapter.request_redraw_now();
                return;
            }
        }

        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed {
                position: pos,
                button,
            }
        } else {
            WindowEvent::PointerReleased {
                position: pos,
                button,
            }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    /// Handles keyboard input while the Screenshot UI is open.
    /// Esc cancels, Enter/Space captures, Left/Right cycles windows or modes.
    pub fn on_key(&mut self, keysym: u32, pressed: bool) {
        if !self.open || !pressed {
            return;
        }
        match keysym {
            // Escape
            0xff1b => {
                self.region_drag = None;
                self.actions.borrow_mut().push(ScreenshotAction::Cancel);
            }
            // Return / KP_Enter / Space
            0xff0d | 0xff8d | 0x0020 => {
                self.actions.borrow_mut().push(ScreenshotAction::Capture {
                    mode: self.mode.get(),
                    kind: self.kind.get(),
                    region: self.region.get(),
                    window_id: self.selected_window_id.get(),
                    show_pointer: self.show_pointer(),
                });
            }
            // Left / Right arrows
            0xff51 | 0xff53 => {
                let delta: isize = if keysym == 0xff51 { -1 } else { 1 };
                if self.mode.get() == CaptureMode::Window && !self.window_ids_order.is_empty() {
                    let cur_idx = self
                        .selected_window_id
                        .get()
                        .and_then(|id| self.window_ids_order.iter().position(|&w| w == id))
                        .unwrap_or(0);
                    let next_idx = (cur_idx as isize + delta)
                        .rem_euclid(self.window_ids_order.len() as isize)
                        as usize;
                    let next_id = self.window_ids_order[next_idx];
                    self.selected_window_id.set(Some(next_id));
                    self.component.set_selected_window_id(next_id as i32);
                    self.adapter.request_redraw_now();
                } else {
                    let next_m = (self.mode.get() as i32 + delta as i32).rem_euclid(3);
                    let next = CaptureMode::from_i32(next_m);
                    self.set_mode(next);
                    self.actions
                        .borrow_mut()
                        .push(ScreenshotAction::ModeChanged(next));
                }
            }
            // Up / Down arrows: the previous or next monitor
            0xff52 | 0xff54 if self.monitors.1 > 1 => {
                let (active, count) = self.monitors;
                let next = (active + if keysym == 0xff52 { count - 1 } else { 1 }) % count;
                self.actions.borrow_mut().push(ScreenshotAction::MonitorSelected(next));
            }
            // Tab switches capture mode
            0xff09 => {
                let next = CaptureMode::from_i32((self.mode.get() as i32 + 1) % 3);
                self.set_mode(next);
                self.actions
                    .borrow_mut()
                    .push(ScreenshotAction::ModeChanged(next));
            }
            _ => {}
        }
    }

    pub fn take_actions(&self) -> Vec<ScreenshotAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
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
        if !self.open {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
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

fn rgb(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub(crate) fn window_fallback_style(app_id: &str, icons: &Icons<'_>) -> (Image, Color, Color) {
    let lc = app_id.to_ascii_lowercase();
    if lc.contains("file") {
        (icons.get_folder(), rgb(0x38BDF8), rgb(0x2563EB))
    } else if lc.contains("term") {
        (icons.get_terminal(), rgb(0x334155), rgb(0x0F172A))
    } else if lc.contains("setting") {
        (icons.get_settings(), rgb(0x94A3B8), rgb(0x475569))
    } else if lc.contains("monitor") {
        (icons.get_activity(), rgb(0x34D399), rgb(0x0D9488))
    } else if lc.contains("firewall") {
        (icons.get_shield(), rgb(0x10B981), rgb(0x0EA5E9))
    } else if lc.contains("store") {
        (icons.get_store(), rgb(0x22D3EE), rgb(0x6366F1))
    } else {
        (icons.get_apps(), rgb(0x6366F1), rgb(0x38BDF8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_layout_centers_horizontally_and_sits_near_bottom() {
        let p = compute_pill_rect(1920.0, 1200.0, 640.0, 80.0);
        assert_eq!(p.x, 640.0);
        assert_eq!(p.y, 1200.0 - 80.0 - 28.0);
        assert_eq!(p.w, 640.0);
        assert_eq!(p.h, 80.0);

        let small = compute_pill_rect(1280.0, 800.0, 640.0, 80.0);
        assert_eq!(small.x, 320.0);
        assert_eq!(small.y, 800.0 - 80.0 - 28.0);
    }

    #[test]
    fn region_handles_hit_test_corners_edges_interior_and_outside() {
        let r = RectF::new(200.0, 150.0, 400.0, 300.0);
        assert_eq!(hit_test_region_handle(r, 200.0, 150.0), RegionDragKind::TopLeft);
        assert_eq!(hit_test_region_handle(r, 600.0, 150.0), RegionDragKind::TopRight);
        assert_eq!(hit_test_region_handle(r, 200.0, 450.0), RegionDragKind::BottomLeft);
        assert_eq!(hit_test_region_handle(r, 600.0, 450.0), RegionDragKind::BottomRight);
        assert_eq!(hit_test_region_handle(r, 400.0, 150.0), RegionDragKind::Top);
        assert_eq!(hit_test_region_handle(r, 400.0, 450.0), RegionDragKind::Bottom);
        assert_eq!(hit_test_region_handle(r, 200.0, 300.0), RegionDragKind::Left);
        assert_eq!(hit_test_region_handle(r, 600.0, 300.0), RegionDragKind::Right);
        assert_eq!(hit_test_region_handle(r, 400.0, 300.0), RegionDragKind::Move);
        assert_eq!(hit_test_region_handle(r, 50.0, 50.0), RegionDragKind::New);
    }

    #[test]
    fn region_drag_and_resize_clamp_within_screen_and_enforce_min_size() {
        let start = RectF::new(200.0, 150.0, 400.0, 300.0);

        // Move far past bottom-right clamps cleanly inside 1280x800 without shrinking.
        let moved = apply_region_drag(
            RegionDragKind::Move,
            start,
            (300.0, 250.0),
            (2000.0, 1500.0),
            1280.0,
            800.0,
        );
        assert_eq!(moved, RectF::new(880.0, 500.0, 400.0, 300.0));

        // Resize TopLeft past BottomRight enforces MIN_REGION_SIZE.
        let shrunk = apply_region_drag(
            RegionDragKind::TopLeft,
            start,
            (200.0, 150.0),
            (900.0, 900.0),
            1280.0,
            800.0,
        );
        assert_eq!(shrunk.w, MIN_REGION_SIZE);
        assert_eq!(shrunk.h, MIN_REGION_SIZE);
        assert_eq!(shrunk.x + shrunk.w, 600.0);
        assert_eq!(shrunk.y + shrunk.h, 450.0);

        // Resize BottomRight past output edges clamps to 1280x800.
        let grown = apply_region_drag(
            RegionDragKind::BottomRight,
            start,
            (600.0, 450.0),
            (1500.0, 1200.0),
            1280.0,
            800.0,
        );
        assert_eq!(grown, RectF::new(200.0, 150.0, 1080.0, 650.0));
    }

    #[test]
    fn fractional_scale_crop_maps_logical_to_physical_pixels() {
        // 1920x1200 physical at 1.25x scale = 1536x960 logical.
        let logical = RectF::new(100.0, 80.0, 400.0, 240.0);
        let (px, py, pw, ph) = logical_to_physical_crop(logical, 1.25, 1920, 1200);
        assert_eq!((px, py, pw, ph), (125, 100, 500, 300));
    }

    #[test]
    fn pictures_and_videos_remember_the_pointer_apart() {
        let tmp = std::env::temp_dir();
        let mut layer =
            ScreenshotLayer::new_software(1280, 800, 1.0, &tmp, &Settings::default()).expect("layer");
        layer.open(CaptureMode::Screen, CaptureKind::Screenshot, "eDP-1", None);
        assert!(!layer.show_pointer(), "a picture is without it");
        layer.component.invoke_kind_selected(CaptureKind::Record as i32);
        assert!(layer.show_pointer() && layer.component.get_show_pointer(), "a video is with it");
        layer.component.invoke_toggle_pointer();
        assert!(!layer.show_pointer() && !layer.component.get_show_pointer());
        assert!(layer
            .actions
            .borrow()
            .iter()
            .any(|a| matches!(a, ScreenshotAction::ShowPointerChanged(CaptureKind::Record, false))));
        layer.component.invoke_kind_selected(CaptureKind::Screenshot as i32);
        layer.component.invoke_toggle_pointer();
        assert!(layer.show_pointer(), "the picture's own choice");
        layer.component.invoke_kind_selected(CaptureKind::Record as i32);
        assert!(!layer.show_pointer(), "the video's stayed");
    }

    #[test]
    fn window_picker_arranges_and_selects_windows() {
        let tmp = std::env::temp_dir().join(format!("favor-shot-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let settings = Settings::default();
        let mut layer =
            ScreenshotLayer::new_software(1280, 800, 1.0, &tmp, &settings).expect("layer");
        layer.open(CaptureMode::Window, CaptureKind::Screenshot, "eDP-1", None);
        layer.sync_windows(
            &[
                ScreenshotWindowInput {
                    id: 10,
                    app_id: "favor-files".into(),
                    title: "Files".into(),
                    size: (900.0, 600.0),
                    thumb: None,
                },
                ScreenshotWindowInput {
                    id: 20,
                    app_id: "favor-terminal".into(),
                    title: "Terminal".into(),
                    size: (800.0, 500.0),
                    thumb: None,
                },
            ],
            Some(20),
        );
        assert_eq!(layer.selected_window_id(), Some(20));
        assert!(layer.window_rect(10).is_some());
        assert!(layer.window_rect(20).is_some());

        // Right arrow cycles selection from 20 -> 10.
        layer.on_key(0xff53, true);
        assert_eq!(layer.selected_window_id(), Some(10));

        // Enter emits Capture for Window 10.
        layer.on_key(0xff0d, true);
        let acts = layer.take_actions();
        assert_eq!(acts.len(), 1);
        assert!(matches!(
            acts[0],
            ScreenshotAction::Capture {
                mode: CaptureMode::Window,
                kind: CaptureKind::Screenshot,
                window_id: Some(10),
                ..
            }
        ));

        // Esc emits Cancel.
        layer.on_key(0xff1b, true);
        assert_eq!(layer.take_actions(), vec![ScreenshotAction::Cancel]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
