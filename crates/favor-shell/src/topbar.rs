//! Top panel (`TopBar`) shell layer controller: manages state, clock, settings, input, and rendering.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, SharedString};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::clock;
use crate::control::{apply_system_status_to_shell_state, SystemStatus};
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::ui::{ShellState, Theme, TopBar};

/// Logical height of the top panel in pixels (matches `Panel` in `ui/panel.slint`).
pub const TOP_BAR_HEIGHT: u32 = 34;

/// Actions emitted by user interactions with the top panel.
#[derive(Debug, Clone, PartialEq)]
pub enum TopBarAction {
    /// Tray icon clicked: item key, button (0 left, 1 right, 2 middle), icon centre x (logical).
    Tray { key: String, button: i32, x: f32 },
    /// Wheel over a tray icon (+1 / -1).
    TrayScroll { key: String, delta: i32 },
    Overview,
    /// 1-based workspace number selected by clicking a workspace dot.
    SwitchWorkspace(u32),
    ToggleCalendar,
    ToggleControl,
    PowerMenu,
    StopRecording,
}

/// Formats an elapsed recording duration in seconds as `MM:SS` (or `H:MM:SS` past 1 hour).
pub fn format_recording_elapsed(elapsed_secs: u64) -> String {
    let hours = elapsed_secs / 3600;
    let mins = (elapsed_secs % 3600) / 60;
    let secs = elapsed_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Output of a CPU software-renderer frame for a shell layer.
#[derive(Debug)]
pub struct SoftwareFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    /// Damaged physical rectangles `(x, y, width, height)` in buffer coordinates.
    pub damage: Vec<(i32, i32, i32, i32)>,
}

/// Embedded Slint `TopBar` layer supporting both GPU (FemtoVG) and CPU (Software) rendering.
pub struct TopBarLayer {
    component: TopBar,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<TopBarAction>>>,
    last_pointer_pos: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    logical_width: u32,
    scale: f32,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl TopBarLayer {
    /// Creates a GPU-accelerated `TopBar` layer sharing the compositor's EGL context.
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        logical_w: u32,
        scale: f32,
    ) -> Result<Self, String> {
        init_platform()?;
        let logical_w = logical_w.max(1);
        let scale = if scale.is_finite() && scale > 0.1 {
            scale.clamp(0.5, 4.0)
        } else {
            1.0
        };
        let phys_w = ((logical_w as f32) * scale).round().max(1.0) as u32;
        let phys_h = ((TOP_BAR_HEIGHT as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, phys_w, phys_h)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, logical_w, scale)
    }

    /// Creates a CPU software-rendered `TopBar` layer (for Pixman fallback and headless tests).
    pub fn new_software(logical_w: u32, scale: f32) -> Result<Self, String> {
        init_platform()?;
        let logical_w = logical_w.max(1);
        let scale = if scale.is_finite() && scale > 0.1 {
            scale.clamp(0.5, 4.0)
        } else {
            1.0
        };
        let adapter = LayerWindowAdapter::new_software(
            logical_w,
            TOP_BAR_HEIGHT,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, logical_w, scale)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        logical_w: u32,
        scale: f32,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), TopBar::new)
            .map_err(|e| format!("TopBar::new failed: {e}"))?;

        let actions = Rc::new(RefCell::new(Vec::new()));
        {
            let q = actions.clone();
            component.on_overview(move || {
                q.borrow_mut().push(TopBarAction::Overview);
            });
        }
        {
            let q = actions.clone();
            component.on_workspace(move |idx| {
                if idx >= 0 {
                    q.borrow_mut().push(TopBarAction::SwitchWorkspace(idx as u32 + 1));
                }
            });
        }
        {
            let q = actions.clone();
            component.on_toggle_calendar(move || {
                q.borrow_mut().push(TopBarAction::ToggleCalendar);
            });
        }
        {
            let q = actions.clone();
            component.on_toggle_control(move || {
                q.borrow_mut().push(TopBarAction::ToggleControl);
            });
        }
        {
            let q = actions.clone();
            component.on_power_menu(move || {
                q.borrow_mut().push(TopBarAction::PowerMenu);
            });
        }
        {
            let q = actions.clone();
            component.on_tray_click(move |key, button, x| {
                q.borrow_mut().push(TopBarAction::Tray { key: key.to_string(), button, x });
            });
        }
        {
            let q = actions.clone();
            component.on_tray_scroll(move |key, delta| {
                q.borrow_mut().push(TopBarAction::TrayScroll { key: key.to_string(), delta });
            });
        }
        {
            let q = actions.clone();
            component.on_stop_recording(move || {
                q.borrow_mut().push(TopBarAction::StopRecording);
            });
        }

        // Clear preview placeholder values immediately so real hardware state (not 76% / Home-5G)
        // is shown from the very first frame.
        let st = component.global::<ShellState>();
        apply_system_status_to_shell_state(&st, &SystemStatus::default());
        st.set_unread(0);
        st.set_active_app(SharedString::new());

        component
            .show()
            .map_err(|e| format!("TopBar::show failed: {e}"))?;
        adapter.sync_initial_geometry(logical_w, TOP_BAR_HEIGHT, scale);

        Ok(Self {
            component,
            adapter,
            actions,
            last_pointer_pos: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            logical_width: logical_w,
            scale,
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        })
    }

    /// Logical width of the panel.
    pub fn logical_width(&self) -> u32 {
        self.logical_width
    }

    /// Current UI scale factor.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Physical pixel dimensions `(width, height)`.
    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    /// Resizes the panel to match an output width/scale change.
    pub fn resize(&mut self, logical_w: u32, scale: f32) -> bool {
        let logical_w = logical_w.max(1);
        let changed = self
            .adapter
            .set_logical_size_and_scale(logical_w, TOP_BAR_HEIGHT, scale);
        self.logical_width = logical_w;
        self.scale = self.adapter.scale_factor();
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    /// Applies theme, accent, animations, language, panel options, and clock from `Settings`.
    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
        );

        let st = self.component.global::<ShellState>();
        if st.get_show_battery_percent() != settings.panel.show_battery_percent {
            st.set_show_battery_percent(settings.panel.show_battery_percent);
        }
        let ws_count = settings.desktop.workspaces.max(1) as i32;
        if st.get_workspaces() != ws_count {
            st.set_workspaces(ws_count);
        }

        self.update_clock(settings);
        self.adapter.request_redraw_now();
    }

    /// Refreshes `ShellState.clock` and `ShellState.date_short` using `favor_shell::clock`.
    /// Returns `true` if either string actually changed.
    pub fn update_clock(&mut self, settings: &Settings) -> bool {
        let dt = clock::now(&settings.locale.timezone);
        let time_str = clock::time_text(&dt, settings.panel.clock_24h, settings.panel.show_seconds);
        let date_str = if settings.panel.show_date {
            clock::short_date(&dt, &settings.locale.language)
        } else {
            String::new()
        };

        let st = self.component.global::<ShellState>();
        let mut changed = false;
        if st.get_clock().as_str() != time_str {
            st.set_clock(SharedString::from(time_str));
            changed = true;
        }
        if st.get_date_short().as_str() != date_str {
            st.set_date_short(SharedString::from(date_str));
            changed = true;
        }
        changed
    }

    /// Computes exact duration until the next clock boundary (next second if `show_seconds`,
    /// otherwise next minute) plus a small safety margin so idle wakeups happen at most once
    /// per displayed tick.
    pub fn next_clock_tick_delay(show_seconds: bool) -> Duration {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let subsec_nanos = now.subsec_nanos();
        let rem_nanos_in_sec = 1_000_000_000u32.saturating_sub(subsec_nanos);
        let margin = Duration::from_millis(20);
        if show_seconds {
            Duration::from_nanos(u64::from(rem_nanos_in_sec)) + margin
        } else {
            let secs_into_min = now.as_secs() % 60;
            let whole_secs_left = 59u64.saturating_sub(secs_into_min);
            Duration::from_secs(whole_secs_left)
                + Duration::from_nanos(u64::from(rem_nanos_in_sec))
                + margin
        }
    }

    /// Updates workspace indicator, focused application name, and keyboard layout label.
    /// Returns `true` if any visible field changed.
    pub fn update_wm_state(
        &mut self,
        active_workspace_1based: u32,
        workspace_count: u32,
        active_app: &str,
        layout_short: &str,
    ) -> bool {
        let st = self.component.global::<ShellState>();
        let mut changed = false;

        let ws_idx = active_workspace_1based.saturating_sub(1) as i32;
        if st.get_workspace() != ws_idx {
            st.set_workspace(ws_idx);
            changed = true;
        }
        let ws_count = workspace_count.max(1) as i32;
        if st.get_workspaces() != ws_count {
            st.set_workspaces(ws_count);
            changed = true;
        }
        if st.get_active_app().as_str() != active_app {
            st.set_active_app(SharedString::from(active_app));
            changed = true;
        }
        let layout_upper = layout_short.to_ascii_uppercase();
        if st.get_layout().as_str() != layout_upper {
            st.set_layout(SharedString::from(layout_upper));
            changed = true;
        }
        changed
    }

    /// Pushes live hardware/network/audio/DND state into the top bar's `ShellState`.
    pub fn apply_system_status(&mut self, status: &SystemStatus) -> bool {
        let st = self.component.global::<ShellState>();
        let changed = apply_system_status_to_shell_state(&st, status);
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Logical bounding box of the centred date/clock button on the panel.
    pub fn clock_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_clock_btn_x(),
            4.0,
            self.component.get_clock_btn_w(),
            (TOP_BAR_HEIGHT.saturating_sub(8)) as f32,
        )
    }

    /// Logical bounding box of the right-hand indicators (ControlCenter) button on the panel.
    pub fn control_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_control_btn_x(),
            4.0,
            self.component.get_control_btn_w(),
            (TOP_BAR_HEIGHT.saturating_sub(8)) as f32,
        )
    }

    /// Logical bounding box of the right-hand power button on the panel.
    pub fn power_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_power_btn_x(),
            4.0,
            self.component.get_power_btn_w(),
            (TOP_BAR_HEIGHT.saturating_sub(8)) as f32,
        )
    }

    /// Updates active highlight state on the top panel's calendar and control buttons.
    pub fn set_popover_states(&mut self, control_open: bool, calendar_open: bool) -> bool {
        let mut changed = false;
        if self.component.get_control_open() != control_open {
            self.component.set_control_open(control_open);
            changed = true;
        }
        if self.component.get_calendar_open() != calendar_open {
            self.component.set_calendar_open(calendar_open);
            changed = true;
        }
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Updates active highlight state on the top panel's power button.
    pub fn set_power_open(&mut self, open: bool) -> bool {
        if self.component.get_power_open() != open {
            self.component.set_power_open(open);
            self.adapter.request_redraw_now();
            true
        } else {
            false
        }
    }

    /// Updates the unread notification indicator dot next to the panel clock.
    /// Tray icons of running programs (empty hides the tray).
    pub fn set_tray(&mut self, items: Vec<crate::ui::TrayIcon>) {
        self.component.set_tray(slint::ModelRc::new(slint::VecModel::from(items)));
        self.adapter.request_redraw_now();
    }

    pub fn set_unread(&mut self, unread: u32) -> bool {
        let st = self.component.global::<ShellState>();
        let count = unread as i32;
        if st.get_unread() != count {
            st.set_unread(count);
            self.adapter.request_redraw_now();
            true
        } else {
            false
        }
    }

    /// Updates the screen recording indicator badge and elapsed timer in the top bar.
    pub fn set_recording(&mut self, active: bool, elapsed_secs: u64) -> bool {
        let st = self.component.global::<ShellState>();
        let time_str = format_recording_elapsed(elapsed_secs);
        let mut changed = false;
        if st.get_recording() != active {
            st.set_recording(active);
            changed = true;
        }
        if active && st.get_recording_time().as_str() != time_str {
            st.set_recording_time(SharedString::from(time_str));
            changed = true;
        }
        if changed {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Delivers pointer enter/motion in panel-local logical coordinates.
    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer_pos.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    /// Delivers pointer exit from the panel.
    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    /// Delivers pointer button press/release (Linux evdev button code) at the last pointer position.
    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        let position = self.last_pointer_pos.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    /// Delivers pointer wheel/scroll delta at the last pointer position.
    pub fn on_pointer_scroll(&self, delta_x: f32, delta_y: f32) {
        let position = self.last_pointer_pos.get();
        let _ = self.adapter.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x,
            delta_y,
        });
    }

    /// Delivers a keyboard key press/release translated from XKB keysym + UTF-8 text.
    pub fn on_key(&self, keysym: u32, utf8: Option<&str>, pressed: bool) {
        let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) else {
            return;
        };
        let event = if pressed {
            WindowEvent::KeyPressed { text }
        } else {
            WindowEvent::KeyReleased { text }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    /// Drains queued callbacks triggered by Slint input handling.
    pub fn take_actions(&self) -> Vec<TopBarAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// Returns `true` if the layer has pending visual updates.
    pub fn needs_redraw(&self) -> bool {
        self.adapter.needs_redraw()
    }

    /// Returns `true` while Slint animations are active on the panel.
    pub fn has_active_animations(&self) -> bool {
        self.adapter.has_active_animations()
    }

    /// Marks the panel dirty so it redraws on the next frame.
    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    /// Returns the underlying `GlLayer` if this panel uses FemtoVG GPU rendering.
    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    /// Renders via FemtoVG into the shared GL texture if dirty. Returns `Ok(Some(generation))` when drawn.
    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        self.adapter.render_gl_if_needed()
    }

    /// Renders via Slint's software renderer if dirty, returning the updated buffer and damage.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::update_timers_and_animations;

    #[test]
    fn software_topbar_renders_and_sleeps_when_idle() {
        let mut bar = TopBarLayer::new_software(1280, 1.0).expect("create software topbar");
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        bar.apply_settings(&settings);
        bar.update_wm_state(2, 4, "Параметры", "ru");
        update_timers_and_animations();

        assert!(bar.needs_redraw());
        let frame = bar.render_software_if_needed().expect("initial render must produce pixels");
        assert_eq!((frame.width, frame.height), (1280, TOP_BAR_HEIGHT));
        assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
        assert!(!frame.damage.is_empty());

        // Second pass with no events must not redraw (idle = 0 frames).
        update_timers_and_animations();
        assert!(!bar.needs_redraw());
        assert!(!bar.has_active_animations());
        assert!(bar.render_software_if_needed().is_none());

        // Moving pointer over the center clock button highlights it and requests a redraw.
        bar.on_pointer_motion(640.0, 17.0);
        update_timers_and_animations();
        assert!(bar.needs_redraw(), "hovering a panel button must request redraw");
        assert!(bar.render_software_if_needed().is_some());

        // Clicking a workspace dot queues SwitchWorkspace; clicking overview padding queues Overview.
        bar.on_pointer_motion(24.0, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        bar.on_pointer_motion(12.0, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        let actions = bar.take_actions();
        assert!(
            actions.contains(&TopBarAction::SwitchWorkspace(1)),
            "clicking first workspace dot must emit SwitchWorkspace(1), got: {actions:?}"
        );
        assert!(
            actions.contains(&TopBarAction::Overview),
            "clicking overview button padding must emit Overview, got: {actions:?}"
        );
    }

    #[test]
    fn clock_tick_delay_is_bounded_for_minutes_and_seconds() {
        let sec = TopBarLayer::next_clock_tick_delay(true);
        assert!(sec > Duration::ZERO && sec <= Duration::from_millis(1050));
        let min = TopBarLayer::next_clock_tick_delay(false);
        assert!(min > Duration::ZERO && min <= Duration::from_secs(61));
    }

    #[test]
    fn topbar_1600_button_hit_regions() {
        let mut bar = TopBarLayer::new_software(1024, 1.0).expect("create 1024 topbar");
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        bar.apply_settings(&settings);
        bar.update_wm_state(1, 4, "", "ru");
        update_timers_and_animations();
        let _ = bar.render_software_if_needed();

        // Resize to 1600 with a long active app title and VM Ethernet-only status.
        bar.resize(1600, 1.0);
        bar.apply_system_status(&SystemStatus {
            ethernet_connected: true,
            ethernet_name: "eth0".into(),
            ..Default::default()
        });
        bar.update_wm_state(1, 4, "Параметры системы — Дисплей", "ru");
        update_timers_and_animations();
        let _ = bar.render_software_if_needed();

        let clock_rect = bar.clock_button_rect();
        let ctrl_rect = bar.control_button_rect();
        let pwr_rect = bar.power_button_rect();

        // Clock must remain truly centred on the 1600 px bar regardless of active-app width.
        let clock_center = clock_rect.x + clock_rect.w * 0.5;
        assert!(
            (clock_center - 800.0).abs() <= 2.0,
            "clock button must be centred at x=800, got rect={clock_rect:?}"
        );
        assert!(ctrl_rect.x > 1400.0 && ctrl_rect.w > 30.0, "control rect={ctrl_rect:?}");
        assert!(pwr_rect.x > ctrl_rect.right() && pwr_rect.right() <= 1600.0, "power rect={pwr_rect:?}");

        // Clicking the middle of the clock opens CalendarPopover.
        bar.on_pointer_motion(clock_center, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        assert_eq!(bar.take_actions(), vec![TopBarAction::ToggleCalendar]);

        // Clicking empty panel space to the right of the clock must NOT open ControlCenter.
        bar.on_pointer_motion(clock_rect.right() + 40.0, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        assert_eq!(bar.take_actions(), vec![]);

        // Clicking the middle of the indicators opens ControlCenter.
        let ctrl_center = ctrl_rect.x + ctrl_rect.w * 0.5;
        bar.on_pointer_motion(ctrl_center, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        assert_eq!(bar.take_actions(), vec![TopBarAction::ToggleControl]);

        // Clicking the power icon opens PowerMenu.
        let pwr_center = pwr_rect.x + pwr_rect.w * 0.5;
        bar.on_pointer_motion(pwr_center, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        assert_eq!(bar.take_actions(), vec![TopBarAction::PowerMenu]);
    }
}
