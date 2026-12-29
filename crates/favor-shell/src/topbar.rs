//! Top panel (`TopBar`) shell layer controller: manages state, clock, settings, input, and rendering.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model, LogicalPosition, SharedString};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::clock;
use crate::control::{apply_system_status_to_shell_state, SystemStatus};
use crate::desktop::RectF;
use crate::gl_layer::GlLayer;
use crate::lock::GlyphModel;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::notify::NotifyNote;
use crate::ui::{Icons, ShellState, Theme, TopBar};

/// `max_notif_static_icons`
const NOTE_ICONS: usize = 4;

/// Logical height of the top panel in pixels (matches `Panel` in `ui/panel.slint`).
pub const TOP_BAR_HEIGHT: u32 = 34;

/// The height of the bar at the size of the elements chosen in Settings.
pub fn height() -> u32 {
    (TOP_BAR_HEIGHT as f32 * crate::elements()).round() as u32
}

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
    /// The badge of remote help: end it.
    EndHelp,
    /// The gamepad beside the indicators while a game is in front.
    OpenGameBar,
    /// Uno Next Suite top-bar actions.
    OpenSpotlight,
    OpenPrivacy,
    /// The chip over an open panel.
    OpenPrivacyList,
    /// The note of the work whose chip was pressed.
    OpenGoing(u32),
    OpenFocus,
    ToggleCaptions,
    /// The keyboard layout label: the next layout.
    SwitchLayout,
    /// A click on the bar beside every button.
    EmptyClick,
    /// The player: as [`crate::dock::DockAction::Player`].
    Player { name: String, command: String },
}

/// What the red chip of a recording tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordTime {
    /// Seconds that are left before it.
    BeginsIn(u64),
    Goes(u64),
}

impl RecordTime {
    pub fn text(self) -> String {
        match self {
            Self::BeginsIn(left) => left.to_string(),
            Self::Goes(secs) => format_recording_elapsed(secs),
        }
    }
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
    clock_glyphs: GlyphModel,
    recording_glyphs: GlyphModel,
    /// Programs of the notes in the list, as they are shown.
    notes: Vec<(String, String, u8)>,
    /// Every note of the list, the newest first, and the program in front (desktop id, name).
    listed: Vec<NotifyNote>,
    front: (String, String),
    going: Rc<slint::VecModel<crate::ui::Going>>,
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
        let phys_h = ((height() as f32) * scale).round().max(1.0) as u32;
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
            height(),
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
            component.on_empty_clicked(move || {
                q.borrow_mut().push(TopBarAction::EmptyClick);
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
            component.on_switch_layout(move || {
                q.borrow_mut().push(TopBarAction::SwitchLayout);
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
        {
            let q = actions.clone();
            component.on_end_help(move || {
                q.borrow_mut().push(TopBarAction::EndHelp);
            });
        }
        {
            let q = actions.clone();
            component.on_open_game_bar(move || {
                q.borrow_mut().push(TopBarAction::OpenGameBar);
            });
        }
        {
            let q = actions.clone();
            component.on_open_spotlight(move || {
                q.borrow_mut().push(TopBarAction::OpenSpotlight);
            });
        }
        {
            let q = actions.clone();
            component.on_open_going(move |id| q.borrow_mut().push(TopBarAction::OpenGoing(id as u32)));
            let q = actions.clone();
            component.on_open_privacy_list(move || q.borrow_mut().push(TopBarAction::OpenPrivacyList));
            let q = actions.clone();
            component.on_open_privacy(move || {
                q.borrow_mut().push(TopBarAction::OpenPrivacy);
            });
        }
        {
            let q = actions.clone();
            component.on_open_focus(move || {
                q.borrow_mut().push(TopBarAction::OpenFocus);
            });
        }
        {
            let q = actions.clone();
            component.on_toggle_captions(move || {
                q.borrow_mut().push(TopBarAction::ToggleCaptions);
            });
        }

        {
            let q = actions.clone();
            crate::tray::on_player_command(&component.global::<ShellState>(), component.as_weak(), move |name, command| {
                q.borrow_mut().push(TopBarAction::Player { name, command });
            });
        }

        // Clear preview placeholder values immediately so real hardware state (not 76% / Home-5G)
        // is shown from the very first frame.
        let st = component.global::<ShellState>();
        apply_system_status_to_shell_state(&st, &SystemStatus::default());
        st.set_unread(0);
        st.set_active_app(SharedString::new());
        let (clock_glyphs, recording_glyphs) = (GlyphModel::new(), GlyphModel::new());
        st.set_clock_glyphs(clock_glyphs.model());
        st.set_recording_glyphs(recording_glyphs.model());

        let going = Rc::new(slint::VecModel::default());
        st.set_going(going.clone().into());

        component
            .show()
            .map_err(|e| format!("TopBar::show failed: {e}"))?;
        adapter.scale_with_elements();
        adapter.sync_initial_geometry(logical_w, height(), scale);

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
            clock_glyphs,
            recording_glyphs,
            notes: Vec::new(),
            listed: Vec::new(),
            front: Default::default(),
            going,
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
            .set_logical_size_and_scale(logical_w, height(), scale);
        self.logical_width = logical_w;
        self.scale = self.adapter.scale_factor();
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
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
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );

        let st = self.component.global::<ShellState>();
        if st.get_show_battery_percent() != settings.panel.show_battery_percent {
            st.set_show_battery_percent(settings.panel.show_battery_percent);
        }
        let at = favor_config::dock_parts::parts(&settings.dock.parts).iter().position(|p| *p == ("player", true));
        st.set_at_player(at.map_or(-1, |i| i as i32));
        let active_focus = if settings.profiles.active_id.is_empty() {
            String::new()
        } else {
            settings
                .profiles
                .items
                .iter()
                .find(|p| p.id == settings.profiles.active_id)
                .map(|p| p.shown_name())
                .unwrap_or_else(|| settings.profiles.active_id.clone())
        };
        if st.get_focus_profile().as_str() != active_focus {
            st.set_focus_profile(SharedString::from(active_focus));
        }
        self.update_clock(settings);
        self.adapter.request_redraw_now();
    }

    /// What programs use now: the camera, the microphone, the picture of the screen.
    pub fn set_privacy_sensors(&mut self, s: favor_config::privacy::Sensors) {
        let st = self.component.global::<ShellState>();
        let now = (st.get_privacy_cam_active(), st.get_privacy_mic_active(), st.get_privacy_screen_active());
        if now != (s.camera, s.microphone, s.screen) {
            st.set_privacy_cam_active(s.camera);
            st.set_privacy_mic_active(s.microphone);
            st.set_privacy_screen_active(s.screen);
            self.adapter.request_redraw_now();
        }
    }

    /// What is shown, and how many new uses were told about.
    #[doc(hidden)]
    pub fn privacy_shown(&self) -> (favor_config::privacy::Sensors, i32) {
        let st = self.component.global::<ShellState>();
        let seen = favor_config::privacy::Sensors { camera: st.get_privacy_cam_active(), microphone: st.get_privacy_mic_active(), screen: st.get_privacy_screen_active() };
        (seen, st.get_privacy_event())
    }

    /// Something new uses them: told for a while.
    pub fn tell_privacy(&mut self) {
        let st = self.component.global::<ShellState>();
        st.set_privacy_event(st.get_privacy_event().wrapping_add(1));
        self.adapter.request_redraw_now();
    }

    /// The strip of live captions is on the screen.
    pub fn set_captions(&mut self, on: bool) {
        let st = self.component.global::<ShellState>();
        if st.get_captions_active() != on {
            st.set_captions_active(on);
            self.adapter.request_redraw_now();
        }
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

        let mut changed = self.show_time(&time_str);
        let st = self.component.global::<ShellState>();
        if st.get_date_short().as_str() != date_str {
            st.set_date_short(SharedString::from(date_str));
            changed = true;
        }
        changed
    }

    fn show_time(&mut self, time: &str) -> bool {
        let st = self.component.global::<ShellState>();
        if st.get_clock().as_str() == time {
            return false;
        }
        self.clock_glyphs.set_time(time);
        st.set_clock(time.into());
        true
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

    /// Hides (0) or shows (1) the clock and the right-hand groups (copies of them are flying).
    pub fn set_items_reveal(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        if (self.component.get_items_reveal() - v).abs() > 0.001 {
            self.component.set_items_reveal(v);
            self.adapter.request_redraw_now();
        }
    }

    /// Draws the bar without its glass (for a capture of its groups alone).
    pub fn set_items_only(&mut self, on: bool) {
        if self.component.get_items_only() != on {
            self.component.set_items_only(on);
            self.adapter.request_redraw_now();
        }
    }

    /// Bar-local rectangles of its status groups: tray and badges, indicators, clock, power.
    pub fn status_boxes(&self) -> Vec<RectF> {
        use slint::Model;
        self.component.get_status_boxes().iter().map(|b| RectF::new(b.x, b.y, b.w, b.h).times(crate::elements())).collect()
    }

    /// Logical bounding box of the centred date/clock button on the panel.
    pub fn clock_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_clock_btn_x() * crate::elements(),
            4.0,
            self.component.get_clock_btn_w() * crate::elements(),
            (height() - 8) as f32,
        )
    }

    /// Logical bounding box of the right-hand indicators (ControlCenter) button on the panel.
    pub fn control_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_control_btn_x() * crate::elements(),
            4.0,
            self.component.get_control_btn_w() * crate::elements(),
            (height() - 8) as f32,
        )
    }

    /// Logical bounding box of the right-hand power button on the panel.
    pub fn power_button_rect(&self) -> RectF {
        RectF::new(
            self.component.get_power_btn_x() * crate::elements(),
            4.0,
            self.component.get_power_btn_w() * crate::elements(),
            (height() - 8) as f32,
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

    /// Tray icons as shown now.
    pub fn tray_items(&self) -> Vec<crate::ui::TrayIcon> {
        use slint::Model;
        self.component.get_tray().iter().collect()
    }

    /// Open state of the calendar, quick settings and power menu.
    pub fn popover_states(&self) -> (bool, bool, bool) {
        (self.component.get_calendar_open(), self.component.get_control_open(), self.component.get_power_open())
    }

    /// Copies what the status area of the dock shows into another window's `ShellState`
    /// (the dock's, when the top bar is off). True when something changed.
    pub fn copy_status_to(&self, to: &ShellState<'_>) -> bool {
        let from = self.component.global::<ShellState>();
        let mut changed = false;
        macro_rules! copy {
            ($($get:ident $set:ident),* $(,)?) => {$(
                let v = from.$get();
                if to.$get() != v {
                    to.$set(v);
                    changed = true;
                }
            )*};
        }
        copy!(
            get_clock set_clock, get_clock_glyphs set_clock_glyphs, get_recording_glyphs set_recording_glyphs, get_date_short set_date_short, get_layout set_layout,
            get_has_wifi set_has_wifi, get_wifi_on set_wifi_on, get_wifi_signal set_wifi_signal,
            get_wifi_ssid set_wifi_ssid, get_ethernet_connected set_ethernet_connected,
            get_bt_on set_bt_on, get_bt_device set_bt_device, get_volume set_volume, get_muted set_muted,
            get_battery set_battery, get_charging set_charging, get_plugged set_plugged, get_dnd set_dnd, get_ring set_ring, get_airplane set_airplane,
            get_vpn_state set_vpn_state, get_hotspot_state set_hotspot_state, get_unread set_unread, get_show_battery_percent set_show_battery_percent,
            get_recording set_recording, get_recording_time set_recording_time, get_helper set_helper,
            get_game set_game,
        );
        changed
    }

    /// Updates the unread notification indicator dot next to the panel clock.
    /// Tray icons of running programs (empty hides the tray).
    pub fn set_tray(&mut self, items: Vec<crate::ui::TrayIcon>) {
        self.component.set_tray(slint::ModelRc::new(slint::VecModel::from(items)));
        self.adapter.request_redraw_now();
    }

    /// The program that plays now; none closes the player.
    pub fn set_player(&mut self, player: Option<&crate::tray::Player>) {
        crate::tray::show_player(&self.component.global::<ShellState>(), player);
        self.adapter.request_redraw_now();
    }

    /// Notes of the list, the newest first: one icon of a program, a dot for the rest; what goes
    /// on now has a chip instead.
    pub fn set_notes<'a>(&mut self, notes: impl Iterator<Item = &'a NotifyNote>) {
        self.listed = notes
            .map(|n| NotifyNote {
                id: n.id,
                app: n.app.clone(),
                icon: n.icon.clone(),
                desktop: n.desktop.clone(),
                urgency: n.urgency,
                value: n.value,
                ..Default::default()
            })
            .collect();
        self.show_notes();
    }

    /// The program in front shows its work itself, better than a chip does.
    pub fn set_front(&mut self, desktop: &str, name: &str) {
        if (self.front.0.as_str(), self.front.1.as_str()) != (desktop, name) {
            self.front = (desktop.to_string(), name.to_string());
            self.show_notes();
        }
    }

    /// Notes with a chip: work that is not over, one of a program, the newest.
    fn goings(&self) -> Vec<NotifyNote> {
        let bare = |s: &str| s.trim_end_matches(".desktop").to_lowercase();
        let (desktop, name) = (bare(&self.front.0), bare(&self.front.1));
        let in_front = |n: &NotifyNote| {
            (!desktop.is_empty() && bare(&n.desktop) == desktop) || (!name.is_empty() && bare(&n.app) == name)
        };
        let mut seen = std::collections::HashSet::new();
        let most = if self.logical_width < 600 { 1 } else { 2 };
        self.listed
            .iter()
            .filter(|n| (0..100).contains(&n.value) && seen.insert(n.app.as_str()) && !in_front(n))
            .take(most)
            .cloned()
            .collect()
    }

    fn show_going(&mut self, goings: &[NotifyNote]) {
        let same = self.going.row_count() == goings.len()
            && goings.iter().enumerate().all(|(i, n)| self.going.row_data(i).is_some_and(|g| g.id == n.id as i32));
        if same {
            for (i, n) in goings.iter().enumerate() {
                let mut g = self.going.row_data(i).unwrap();
                if g.progress != n.value {
                    g.progress = n.value;
                    self.going.set_row_data(i, g);
                    self.adapter.request_redraw_now();
                }
            }
            return;
        }
        let dirs = crate::apps::data_dirs(&favor_config::favor_root().join("flatpak"));
        let (icons, mut cache) = (self.component.global::<Icons>(), std::collections::HashMap::new());
        let rows: Vec<_> = goings
            .iter()
            .map(|n| {
                let t = crate::control::build_slint_notice(n, &dirs, &mut cache, &icons, true);
                crate::ui::Going { id: n.id as i32, glyph: t.glyph, icon: t.icon, color_a: t.color_a, color_b: t.color_b, progress: n.value }
            })
            .collect();
        self.going.set_vec(rows);
        self.adapter.request_redraw_now();
    }

    fn show_notes(&mut self) {
        let goings = self.goings();
        self.show_going(&goings);
        // Beside a chip a phone has room for one icon.
        let most = if self.logical_width < 600 && !goings.is_empty() { 1 } else { NOTE_ICONS };
        let mut seen = std::collections::HashSet::new();
        let rest = self.listed.iter().filter(|n| goings.iter().all(|g| g.id != n.id));
        let mut of_programs: Vec<&NotifyNote> = rest.filter(|n| seen.insert(n.app.as_str())).collect();
        let more = of_programs.len() > most;
        of_programs.truncate(most);
        let st = self.component.global::<ShellState>();
        let now: Vec<_> = of_programs.iter().map(|n| (n.icon.clone(), n.desktop.clone(), n.urgency)).collect();
        if now == self.notes && st.get_note_more() == more {
            return;
        }
        let dirs = crate::apps::data_dirs(&favor_config::favor_root().join("flatpak"));
        let (icons, mut cache) = (self.component.global::<Icons>(), std::collections::HashMap::new());
        let tiles: Vec<_> = of_programs
            .into_iter()
            .map(|n| {
                let bare = NotifyNote { icon: n.icon.clone(), desktop: n.desktop.clone(), urgency: n.urgency, ..Default::default() };
                crate::control::build_slint_notice(&bare, &dirs, &mut cache, &icons, true)
            })
            .collect();
        st.set_note_tiles(slint::ModelRc::new(slint::VecModel::from(tiles)));
        st.set_note_more(more);
        self.notes = now;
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

    /// A game is in front: the way to the game bar for fingers.
    pub fn set_game(&mut self, game: bool) -> bool {
        let st = self.component.global::<ShellState>();
        if st.get_game() == game {
            return false;
        }
        st.set_game(game);
        self.adapter.request_redraw_now();
        true
    }

    /// Shows who is connected for remote help (empty: nobody).
    pub fn set_helper(&mut self, name: &str) -> bool {
        let st = self.component.global::<ShellState>();
        if st.get_helper().as_str() == name {
            return false;
        }
        st.set_helper(SharedString::from(name));
        self.adapter.request_redraw_now();
        true
    }

    /// Updates the screen recording indicator badge and elapsed timer in the top bar.
    pub fn set_recording(&mut self, active: bool, time: RecordTime) -> bool {
        let st = self.component.global::<ShellState>();
        let time_str = time.text();
        let mut changed = false;
        if st.get_recording() != active {
            st.set_recording(active);
            changed = true;
        }
        if active && st.get_recording_time().as_str() != time_str {
            self.recording_glyphs.set_time(&time_str);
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
    fn work_that_goes_on_has_a_chip_until_its_program_is_in_front() {
        let mut bar = TopBarLayer::new_software(1280, 1.0).unwrap();
        let note = |id, app: &str, value| NotifyNote { id, app: app.into(), desktop: format!("org.{app}"), value, ..Default::default() };
        let chips = |b: &TopBarLayer| b.going.iter().map(|g| (g.id, g.progress)).collect::<Vec<_>>();
        let icons = |b: &TopBarLayer| b.component.global::<ShellState>().get_note_tiles().row_count();
        let mut notes = vec![note(1, "Files", 40), note(2, "Mail", -1), note(3, "Store", 7), note(4, "Files", 5), note(5, "Web", 100)];
        bar.set_notes(notes.iter());
        assert_eq!(chips(&bar), [(1, 40), (3, 7)]);
        // The older copy, the mail and the finished download stay icons.
        assert_eq!(icons(&bar), 3);
        notes[0].value = 41;
        bar.set_notes(notes.iter());
        assert_eq!(chips(&bar), [(1, 41), (3, 7)]);
        bar.set_front("org.Files.desktop", "");
        assert_eq!(chips(&bar), [(3, 7)]);
        bar.set_front("", "Store");
        assert_eq!(chips(&bar), [(1, 41)]);
        notes.clear();
        bar.set_notes(notes.iter());
        assert!(chips(&bar).is_empty());
        assert_eq!(icons(&bar), 0);
    }

    #[test]
    fn a_phone_has_room_for_one_chip_and_one_icon() {
        let mut bar = TopBarLayer::new_software(400, 1.0).unwrap();
        let note = |id: u32, value| NotifyNote { id, app: id.to_string(), value, ..Default::default() };
        let notes = [note(1, 40), note(2, 50), note(3, -1), note(4, -1)];
        bar.set_notes(notes.iter());
        assert_eq!(bar.going.row_count(), 1);
        let st = bar.component.global::<ShellState>();
        assert_eq!((st.get_note_tiles().row_count(), st.get_note_more()), (1, true));
    }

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

    /// `FAVOR_PREVIEW_DIR` keeps the pictures.
    #[test]
    fn the_bar_shows_that_the_hotspot_is_on() {
        for dark in [true, false] {
            let mut bar = TopBarLayer::new_software(700, 2.0).expect("create software topbar");
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.appearance.dark = dark;
            bar.apply_settings(&settings);
            let mut picture = |state: Option<i32>| {
                let hotspot = state.map(|state| crate::control::HotspotStatus { state, ..Default::default() });
                bar.apply_system_status(&SystemStatus { hotspot, ..SystemStatus::default() });
                update_timers_and_animations();
                bar.force_redraw();
                let f = bar.render_software_if_needed().expect("frame");
                if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                    let img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                    img.save(format!("{dir}/bar-{}-{state:?}.png", if dark { "dark" } else { "light" })).unwrap();
                }
                f.rgba.to_vec()
            };
            let off = picture(None);
            assert!(picture(Some(0)) == off && picture(Some(1)) == off, "only while it shares");
            assert!(picture(Some(2)) != off);
            assert!(picture(Some(0)) == off);
        }
    }

    /// `FAVOR_PREVIEW_DIR` keeps the pictures.
    #[test]
    fn the_top_bar_shows_what_plays_with_its_buttons() {
        for (width, dark) in [(1920u32, true), (1280, false), (420, true)] {
            let mut settings = Settings::default();
            settings.appearance.animations = false;
            settings.appearance.dark = dark;
            let mut bar = TopBarLayer::new_software(width, 1.0).expect("bar");
            bar.apply_settings(&settings);
            let mut picture = |bar: &mut TopBarLayer, name: &str| {
                // The settings put the real time back.
                bar.show_time("11:11");
                bar.force_redraw();
                update_timers_and_animations();
                let f = bar.render_software_if_needed().expect("frame");
                if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                    image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(format!("{dir}/bar-player-{width}-{name}.png")).unwrap();
                }
                f.rgba.to_vec()
            };
            let silence = picture(&mut bar, "silence");
            let mut art = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(32, 32);
            art.make_mut_slice().fill(slint::Rgb8Pixel::new(220, 90, 40));
            let song = crate::tray::Player {
                name: "org.mpris.MediaPlayer2.spotify".into(),
                title: "Океан Ельзи — Без бою".into(),
                artist: "Океан Ельзи".into(),
                art: slint::Image::from_rgb8(art),
                playing: true,
                can_next: true,
                can_previous: true,
                ..Default::default()
            };
            bar.set_player(Some(&song));
            let plays = picture(&mut bar, "plays");
            // A phone has no room for it.
            if width < 600 {
                assert!(plays == silence);
                continue;
            }
            assert!(plays != silence);
            // Its buttons from the left: the picture, previous, pause, next.
            let mut told = Vec::new();
            for x in (width / 2 + 80)..width {
                bar.on_pointer_motion(x as f32, 17.0);
                bar.on_pointer_button(0x110, true);
                bar.on_pointer_button(0x110, false);
                for a in bar.take_actions() {
                    if let TopBarAction::Player { name, command } = a {
                        assert_eq!(name, song.name);
                        if told.last() != Some(&command) {
                            told.push(command);
                        }
                    }
                }
            }
            assert_eq!(told, ["raise", "previous", "toggle", "next"], "{width}");
            bar.on_pointer_leave();
            settings.dock.parts = favor_config::dock_parts::shown(&[], 0, false);
            bar.apply_settings(&settings);
            assert!(picture(&mut bar, "not-wanted") == silence);
            settings.dock.parts.clear();
            bar.apply_settings(&settings);
            bar.set_player(None);
            assert!(picture(&mut bar, "closed") == silence);
        }
    }

    #[test]
    fn windows_of_a_player_are_known_by_its_name() {
        use crate::tray::is_window_of_player as of;
        assert!(of("org.mpris.MediaPlayer2.spotify", "spotify") && of("org.mpris.MediaPlayer2.spotify", "com.spotify.Client"));
        assert!(of("org.mpris.MediaPlayer2.firefox.instance_1_23", "Firefox") && of("org.mpris.MediaPlayer2.vlc", "org.videolan.vlc"));
        assert!(!of("org.mpris.MediaPlayer2.vlc", "vlcsnap") && !of("org.mpris.MediaPlayer2.", "") && !of("", ""));
    }

    /// `FAVOR_PREVIEW_DIR` keeps the pictures.
    #[test]
    fn the_parts_of_the_dock_follow_the_settings_and_the_player() {
        use crate::dock::{DockAction, DockLayer};
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut bar = TopBarLayer::new_software(1600, 1.0).expect("bar");
        bar.apply_settings(&settings);
        bar.show_time("11:11");
        let root = std::env::temp_dir().join(format!("favor-parts-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let show = |dock: &mut DockLayer, name: &str| {
            for _ in 0..5 {
                dock.sync_status(&bar, bar.tray_items());
                update_timers_and_animations();
                let Some(f) = dock.render_software_if_needed() else { break };
                if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                    image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(format!("{dir}/parts-{name}.png")).unwrap();
                }
            }
        };
        let art = {
            let mut b = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(32, 32);
            b.make_mut_slice().fill(slint::Rgb8Pixel::new(220, 90, 40));
            slint::Image::from_rgb8(b)
        };
        let song = crate::tray::Player {
            name: "org.mpris.MediaPlayer2.vlc".into(),
            title: "Океан Ельзи — Без бою".into(),
            artist: "Океан Ельзи".into(),
            art,
            playing: true,
            can_next: true,
            can_previous: false,
            ..Default::default()
        };
        for (style, position) in [
            (favor_config::DockStyle::Floating, favor_config::DockPosition::Bottom),
            (favor_config::DockStyle::Panel, favor_config::DockPosition::Bottom),
            (favor_config::DockStyle::Floating, favor_config::DockPosition::Left),
        ] {
            let mut s = settings.clone();
            (s.dock.style, s.dock.position) = (style, position);
            let tag = format!("{style:?}-{position:?}");
            let upright = position == favor_config::DockPosition::Left;
            let along = |r: &crate::desktop::RectF| if upright { (r.y, r.h) } else { (r.x, r.w) };
            let mut dock = DockLayer::new_software(1600, 1000, 1.0, &root, &s).expect("dock");
            dock.set_status_area(true);
            show(&mut dock, &format!("{tag}-usual"));
            let usual = dock.status_boxes();
            // Tray, indicators, clock, power one after another.
            assert!(along(&usual[1]).0 < along(&usual[2]).0 && along(&usual[2]).0 < along(&usual[3]).0, "{tag}: {usual:?}");
            // The clock first, no power button.
            s.dock.parts = favor_config::dock_parts::shown(&favor_config::dock_parts::moved(&[], 4, 0), 5, false);
            s.dock.parts = favor_config::dock_parts::shown(&s.dock.parts, 1, false);
            dock.apply_settings(&s);
            show(&mut dock, &format!("{tag}-clock-first"));
            let b = dock.status_boxes();
            assert!(along(&b[2]).0 < along(&b[1]).0, "{tag}: {b:?}");
            assert_eq!(along(&b[3]).1, 0.0, "{tag}");
            // The player is there only while something plays, and only when it is wanted.
            let clock_at = |d: &DockLayer| along(&d.status_boxes()[1]).0 - along(&d.status_boxes()[2]).0;
            let apart = clock_at(&dock);
            dock.set_player(Some(&song));
            show(&mut dock, &format!("{tag}-player-off"));
            assert_eq!(clock_at(&dock), apart, "{tag}: the player is not wanted");
            s.dock.parts = favor_config::dock_parts::shown(&s.dock.parts, 1, true);
            dock.apply_settings(&s);
            show(&mut dock, &format!("{tag}-player"));
            assert!(clock_at(&dock) > apart + 60.0, "{tag}: the player stands between the clock and the indicators");
            // Its pause button.
            if !upright {
                let end = dock.status_boxes()[1].x - dock.window_rect().x;
                let y = dock.status_boxes()[1].y - dock.window_rect().y + 20.0;
                let mut told = Vec::new();
                let mut x = end;
                while told.is_empty() && x > 0.0 {
                    dock.on_pointer_motion(x, y);
                    dock.on_pointer_button(0x110, true);
                    dock.on_pointer_button(0x110, false);
                    told.extend(dock.take_actions().into_iter().filter(|a| matches!(a, DockAction::Player { .. })));
                    x -= 6.0;
                }
                assert_eq!(told, [DockAction::Player { name: song.name.clone(), command: "next".into() }], "{tag}");
            }
            dock.on_pointer_leave();
            dock.set_player(None);
            show(&mut dock, &format!("{tag}-silence"));
            assert_eq!(clock_at(&dock), apart, "{tag}");
            // On another monitor: programs, the player and the clock.
            dock.set_aside(&s);
            dock.set_player(Some(&song));
            show(&mut dock, &format!("{tag}-aside"));
            let b = dock.status_boxes();
            assert!(along(&b[2]).1 > 20.0 && along(&b[0]).1 == 0.0 && along(&b[1]).1 == 0.0, "{tag}: {b:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `FAVOR_PREVIEW_DIR` keeps the pictures.
    #[test]
    fn the_status_area_of_the_dock_follows_icons_and_keeps_its_width() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut bar = TopBarLayer::new_software(1600, 1.0).expect("bar");
        bar.apply_settings(&settings);
        let root = std::env::temp_dir().join(format!("favor-status-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut dock = crate::dock::DockLayer::new_software(1600, 900, 1.0, &root, &settings).expect("dock");
        dock.set_status_area(true);
        let icon = |rgb: [u8; 3]| {
            let mut b = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(22, 22);
            b.make_mut_slice().fill(slint::Rgb8Pixel::new(rgb[0], rgb[1], rgb[2]));
            crate::ui::TrayIcon { key: ":1.5/StatusNotifierItem".into(), icon: slint::Image::from_rgb8(b), ..Default::default() }
        };
        let mut picture = |bar: &TopBarLayer, name: &str| {
            // The dock takes its new length a frame later.
            let mut drawn = None;
            for _ in 0..4 {
                dock.sync_status(bar, bar.tray_items());
                update_timers_and_animations();
                let Some(f) = dock.render_software_if_needed() else { break };
                if let Ok(dir) = std::env::var("FAVOR_PREVIEW_DIR") {
                    image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap().save(format!("{dir}/status-{name}.png")).unwrap();
                }
                drawn = Some(f.rgba.to_vec());
            }
            (drawn, dock.status_boxes()[2].w, bar.status_boxes()[2].w)
        };
        let (blue, red) = (icon([40, 90, 220]), icon([220, 40, 40]));
        bar.set_tray(vec![blue]);
        bar.show_time("11:11:11");
        let (before, dock_w, bar_w) = picture(&bar, "blue");
        assert!(before.is_some());
        // Nothing new: nothing is drawn.
        assert!(picture(&bar, "same").0.is_none());
        // The same program with another picture.
        bar.set_tray(vec![red]);
        let after = picture(&bar, "red").0.expect("a new icon is drawn");
        assert!(after.chunks_exact(4).any(|p| p[0] > 200 && p[1] < 60 && p[2] < 60));
        // Narrow and wide digits take the same room.
        for time in ["10:44:58", "20:08:40"] {
            bar.show_time(time);
            let (_, d, b) = picture(&bar, &time.replace(':', "-"));
            assert_eq!((d, b), (dock_w, bar_w), "{time}");
        }
        bar.show_time("8:08:40 PM");
        assert!(picture(&bar, "pm").1 > dock_w);
        let _ = std::fs::remove_dir_all(&root);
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

        // Clicking empty panel space to the right of the clock must NOT open ControlCenter: it
        // only closes whatever panel is open.
        bar.on_pointer_motion(clock_rect.right() + 40.0, 17.0);
        bar.on_pointer_button(0x110, true);
        bar.on_pointer_button(0x110, false);
        assert_eq!(bar.take_actions(), vec![TopBarAction::EmptyClick]);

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
