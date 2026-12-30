//! The always-on screen: while the display rests, one monitor keeps a dim clock on black with the
//! news of the day (`favor_shell::ambient`), the others are off. To the rest of the compositor the
//! screen is off: nothing else is drawn or animated, a frame is made only when the clock or the
//! news change. The way there and back is in `rest`.

use std::time::{Duration, Instant};

use smithay::backend::input::{Device, Event, InputBackend, InputEvent, TouchEvent};
use smithay::output::Output;
use smithay::reexports::calloop::{channel, timer::{TimeoutAction, Timer}, RegistrationToken};
use tracing::{info, warn};

use favor_config::{always_on::AlwaysOnFace, LockNotes};
use favor_shell::{ambient::{AmbientView, MAX_PROGRAMS}, notify::NotifyNote};
use favor_sys::weather::{self, Sky, Weather};

use crate::auto_light::Watcher;
use crate::protocols::idle::Backlight;
use crate::rest::{self, Look};
use crate::state::{Backend, FavorState};

/// The weather is asked for this often, and after a failure.
const WEATHER_EVERY: Duration = Duration::from_secs(30 * 60);
const WEATHER_RETRY: Duration = Duration::from_secs(5 * 60);
/// Older than this it is not the weather now.
const WEATHER_OLD: Duration = Duration::from_secs(2 * 3600);
/// How long the power button is held for the power menu.
const POWER_HOLD: Duration = Duration::from_millis(600);
/// Between two presses that open the camera (`POWER_DOUBLE_TAP_MAX_TIME_MS`).
const POWER_TWICE: Duration = Duration::from_millis(300);
const REST_TICK: Duration = Duration::from_millis(16);
/// How long the screen shows the light of the resting clock after its slider was moved.
const PREVIEW: Duration = Duration::from_millis(1200);
/// The clock goes when its time is over.
const LEAVES: Duration = Duration::from_millis(900);
/// A notification shows it for this long when its time was over.
const NEWS_SHOWN: Duration = Duration::from_secs(10);
/// Called up by hand while Settings keep the screen dark (at night, not charging).
const CALLED_SHOWN: Duration = Duration::from_secs(60);
/// Put down with the screen just turned off, the device moves: that is no lift.
const PUT_DOWN: i64 = 3;

#[derive(Debug, Default)]
pub struct AlwaysOnState {
    /// The answer, its place and when it came.
    weather: Option<(Weather, String, Instant)>,
    /// The place asked about last, and when.
    asked: Option<(String, Instant)>,
    /// Places found by name.
    found: Option<(String, f64, f64)>,
    news: Option<channel::Sender<(String, Option<(f64, f64)>, Result<Weather, String>)>>,
    /// Moves the light on the way to rest and back.
    rest_timer: Option<RegistrationToken>,
    /// The light around, and the one the resting clock is lit for.
    pub(crate) lux: Option<f32>,
    lit_for: Option<f32>,
    /// The brightness in Settings last seen; while its slider moves, the screen shows it.
    slider: Option<u32>,
    preview: Option<(Backlight, RegistrationToken)>,
    /// The end of the time the clock is shown for.
    ends: Option<(Instant, RegistrationToken)>,
    /// That time is over: the screen is dark.
    over: bool,
    /// Called up by a finger, the hand or the mouse.
    called: bool,
    on_mains: bool,
    lift: Option<Watcher>,
    /// Seconds since the start of the system, sleeps counted, when the screen went dark.
    dark_since: i64,
    pub(crate) lid_closed: bool,
    /// Input devices of touchscreens that tell of two taps in a sleep.
    tap_wakers: Vec<String>,
    /// Touchscreens were told to stay awake under a dark screen, or not to.
    feels: Option<bool>,
    /// The power button is down: its timer for the menu.
    power_hold: Option<RegistrationToken>,
    /// The press that woke the screen does nothing else.
    power_woke: bool,
    /// When the button went down last, and the rest that waits for a second press.
    power_last: Option<Instant>,
    power_rests: Option<RegistrationToken>,
    taps: crate::dark_tap::DarkTaps,
}

impl AlwaysOnState {
    pub fn new(s: &favor_config::Settings) -> Self {
        Self { slider: Some(s.always_on.brightness), tap_wakers: favor_config::board::tap_wakers(), ..Default::default() }
    }
}

fn light_note() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into).join("favor-rest-light")
}

fn sky_index(sky: Sky) -> i32 {
    match sky {
        Sky::Clear => 0,
        Sky::ClearNight => 1,
        Sky::Partly => 2,
        Sky::Cloud => 3,
        Sky::Fog => 4,
        Sky::Rain => 5,
        Sky::Snow => 6,
        Sky::Storm => 7,
    }
}

/// The newest note of every program with how many it has, newest first.
fn by_program(notes: Vec<&NotifyNote>) -> Vec<(NotifyNote, i32)> {
    let mut out: Vec<(NotifyNote, i32)> = Vec::new();
    for n in notes {
        match out.iter_mut().find(|(o, _)| o.app == n.app) {
            Some(row) => row.1 += 1,
            None => out.push((n.clone(), 1)),
        }
    }
    out
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Whether a resting screen shows the clock now.
    pub fn always_on_wanted(&self) -> bool {
        let s = &self.wm.settings;
        if !s.always_on.enabled || self.always_on.over || self.builtin_shell.is_installer_mode() || !self.builtin_shell.is_enabled() || !self.is_gpu_backend() {
            return false;
        }
        self.always_on.called || self.always_on_by_itself()
    }

    fn on_mains(&self) -> bool {
        let st = self.builtin_shell.system_status();
        st.battery.is_none() || st.charging
    }

    fn always_on_by_itself(&self) -> bool {
        let s = &self.wm.settings;
        let now = favor_shell::clock::now(&s.locale.timezone);
        s.always_on.wanted(now.hour * 60 + now.minute, self.on_mains())
    }

    fn always_on_outputs(&self) -> Vec<String> {
        let primary = self.shell_primary_output_name();
        self.space
            .outputs()
            .filter(|o| self.builtin_shell.is_panel_output(o, primary.as_deref()))
            .map(Output::name)
            .collect()
    }

    /// How the screen looks at rest with the clock on.
    fn rest_look(&self) -> Look {
        let a = &self.wm.settings.always_on;
        let share = rest::brightness(a.brightness, self.always_on.lit_for.filter(|_| a.adapt));
        match &self.idle.rest_backlight {
            Some(b) => Look { veil: 1.0, clock: 1.0, settled: 1.0, light: (b.max as f32 * share).max(1.0) },
            // No light to lower: the picture itself is darker.
            None => Look { veil: 1.0, clock: share.powf(1.0 / 2.2).max(0.05), settled: 1.0, light: 0.0 },
        }
    }

    fn lit_look(&self) -> Look {
        Look { light: self.idle.rest_backlight.as_ref().map_or(0.0, |b| b.raw as f32), ..Default::default() }
    }

    /// The interface goes into black, its clock into the resting one.
    pub(crate) fn screen_darkens(&mut self) {
        info!("The screen rests with the clock on");
        self.ask_weather();
        self.always_on.lit_for = self.always_on.lux;
        let view = self.always_on_view();
        self.builtin_shell.set_ambient(Some(view));
        self.rest_goes(self.rest_look(), rest::DARKENS);
        self.sync_auto_light();
    }

    /// The screen has just gone off, with the clock or without.
    pub(crate) fn rest_begins(&mut self) {
        self.lock_is_lit(false);
        self.always_on.dark_since = crate::pocket::boot_secs();
        (self.always_on.over, self.always_on.called) = (false, false);
        self.always_on.taps = Default::default();
        self.clock_time_begins();
        self.sync_rotation_watch();
        self.sync_lift();
    }

    fn clock_time_begins(&mut self) {
        self.always_on.on_mains = self.on_mains();
        let mut time = self.wm.settings.always_on.shown_for(self.always_on.on_mains);
        if self.always_on.called && !self.always_on_by_itself() {
            time = Some(time.map_or(CALLED_SHOWN, |t| t.min(CALLED_SHOWN)));
        }
        self.clock_ends_in(time);
    }

    fn clock_ends_in(&mut self, time: Option<Duration>) {
        if let Some((_, t)) = self.always_on.ends.take() {
            self.handle.remove(t);
        }
        let Some(time) = time else { return };
        let timer = self.handle.insert_source(Timer::from_duration(time), |_, _, state| {
            state.always_on.ends = None;
            (state.always_on.over, state.always_on.called) = (true, false);
            state.refresh_always_on();
            TimeoutAction::Drop
        });
        match timer {
            Ok(t) => self.always_on.ends = Some((Instant::now() + time, t)),
            Err(err) => warn!("Always-on screen: {err}"),
        }
    }

    /// The clock is on the resting screen and stays.
    fn clock_is_shown(&self) -> bool {
        self.builtin_shell.is_ambient() && self.builtin_shell.rest.target().clock > 0.0
    }

    /// The clock is on, or a finger is waited for by a touchscreen that is deaf in a sleep. The hand
    /// is noticed there too.
    pub(crate) fn resting_screen_listens(&self) -> bool {
        let a = &self.wm.settings.always_on;
        self.clock_is_shown() || (a.enabled && !self.idle.is_forced_dark() && a.on_tap && self.always_on.tap_wakers.is_empty())
    }

    /// The device was picked up.
    fn lifted(&mut self) {
        if !self.idle.is_screen_off() || self.always_on.lid_closed || crate::pocket::boot_secs() - self.always_on.dark_since < PUT_DOWN {
            return;
        }
        if self.wm.settings.wake.on_lift {
            info!("Picked up: the screen lights");
            self.notify_user_activity();
        } else {
            self.call_clock();
        }
    }

    /// Two taps of a finger on an empty place of the desktop.
    pub(crate) fn desktop_tapped_twice(&mut self) {
        if !self.finger.active {
            return;
        }
        self.tapped_twice();
    }

    /// The same on the lock screen (`KeyguardTouchHandlingInteractor.onDoubleTap`).
    pub(crate) fn tapped_twice(&mut self) {
        use favor_config::wake::DesktopTap;
        match self.wm.settings.wake.desktop_tap {
            DesktopTap::Nothing => {}
            DesktopTap::Screen => {
                self.lock_builtin_session();
                self.screen_off_now();
            }
            DesktopTap::Sleep => self.handle_power_action(favor_shell::power::PowerAction::Sleep),
        }
    }

    /// A finger, the hand or the mouse: the clock again for its time.
    fn call_clock(&mut self) {
        if !self.idle.is_screen_off() || self.idle.is_forced_dark() || !self.wm.settings.always_on.enabled {
            return;
        }
        (self.always_on.over, self.always_on.called) = (false, true);
        self.clock_time_begins();
        self.refresh_always_on();
    }

    /// A notification came while the screen rests.
    pub(crate) fn news_for_resting_screen(&mut self) {
        if self.idle.is_screen_off() && self.wm.settings.always_on.notifications {
            let short = self.always_on.ends.as_ref().is_some_and(|(at, _)| at.saturating_duration_since(Instant::now()) < NEWS_SHOWN);
            if std::mem::take(&mut self.always_on.over) || short {
                self.clock_ends_in(Some(NEWS_SHOWN));
                self.refresh_always_on();
            }
        }
        self.builtin_shell.flash_ambient();
    }

    /// Input on a resting screen that only calls the clock, or means nothing there: `true`, the
    /// screen does not wake from it.
    pub(crate) fn rest_takes<I: InputBackend>(&mut self, event: &InputEvent<I>) -> bool {
        // The cheek on the glass.
        if self.calls.at_ear() && matches!(event, InputEvent::TouchDown { .. } | InputEvent::TouchUp { .. } | InputEvent::TouchMotion { .. } | InputEvent::TouchCancel { .. } | InputEvent::TouchFrame { .. }) {
            if let InputEvent::TouchUp { event } = event {
                if self.finger_lifts(event.slot()) {
                    self.touch_up_at(event.slot(), event.time_msec());
                }
            }
            return true;
        }
        if let InputEvent::Keyboard { event } = event {
            if self.idle.is_screen_off() && !self.wm.settings.wake.on_tap && self.always_on.tap_wakers.contains(&event.device().name()) {
                // Two taps told by the touchscreen: they were to call the clock only.
                if !self.clock_is_shown() {
                    self.call_clock();
                }
                return true;
            }
        }
        if !self.idle.is_screen_off() {
            return false;
        }
        let a = &self.wm.settings.always_on;
        let mouse = a.enabled && a.on_mouse && !self.idle.is_forced_dark();
        match event {
            InputEvent::TouchDown { event } => {
                if let Some(at) = self.touch_location_transformed(event) {
                    self.always_on.taps.down(event.slot(), at, event.time_msec());
                }
            }
            InputEvent::TouchMotion { event } => {
                if let Some(at) = self.touch_location_transformed(event) {
                    self.always_on.taps.motion(at);
                }
            }
            // It came down while the screen was lit: what it began ends with it.
            InputEvent::TouchUp { event } if self.finger_lifts(event.slot()) => self.touch_up_at(event.slot(), event.time_msec()),
            InputEvent::TouchUp { event } => {
                if self.always_on.taps.up(event.slot(), event.time_msec()) {
                    self.dark_tapped_twice();
                }
            }
            InputEvent::TouchCancel { .. } => self.always_on.taps = Default::default(),
            InputEvent::TouchFrame { .. } => {}
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } if mouse => {
                if !self.clock_is_shown() {
                    self.call_clock();
                }
            }
            _ => return false,
        }
        true
    }

    /// Two taps while the screen rests: the clock lights up into the interface, a dark screen does
    /// what Settings say.
    fn dark_tapped_twice(&mut self) {
        let (s, clock) = (&self.wm.settings, self.clock_is_shown());
        if !clock && !s.wake.on_tap {
            if s.always_on.enabled && s.always_on.on_tap && !self.idle.is_forced_dark() {
                return self.call_clock();
            }
            // «Double tap to wake» is there to choose, and it is off.
            if !self.always_on.tap_wakers.is_empty() {
                return;
            }
        }
        self.notify_user_activity();
    }

    /// The sensor processor tells of the hand only while it may be needed.
    fn sync_lift(&mut self) {
        let a = &self.wm.settings.always_on;
        let clock = a.enabled && a.on_lift && !self.idle.is_forced_dark();
        let on = (clock || self.wm.settings.wake.on_lift) && self.idle.is_screen_off() && favor_config::board::may_notice_lift();
        match self.always_on.lift.take() {
            Some(w) if !on => w.stop(self),
            None if on => {
                let read = |line: &str| (line == "lifted").then_some(());
                self.always_on.lift = Watcher::start(self, &["/usr/bin/favor-sensors", "--lift"], read, |state, ()| state.lifted());
            }
            same => self.always_on.lift = same,
        }
    }

    pub(crate) fn always_on_starts(&mut self) {
        // The last one died while the screen rested: its light would stay.
        if let (Some(b), Some(raw)) = (Backlight::now(), std::fs::read_to_string(light_note()).ok().and_then(|t| t.trim().parse().ok())) {
            b.write(raw);
        }
        let _ = std::fs::remove_file(light_note());
        self.sync_feeling();
    }

    fn sync_feeling(&mut self) {
        let a = &self.wm.settings.always_on;
        let on = (a.enabled && a.on_tap) || self.wm.settings.wake.on_tap;
        if self.always_on.feels.replace(on) != Some(on) {
            favor_config::board::feel_when_dark(on);
        }
    }

    /// Input: back to the interface, from wherever the way to rest has come.
    pub(crate) fn screen_lights_up(&mut self) {
        self.lock_is_lit(true);
        (self.always_on.over, self.always_on.called) = (false, false);
        self.clock_ends_in(None);
        self.sync_lift();
        self.sync_rotation_watch();
        let was_alone = std::mem::take(&mut self.builtin_shell.rest.alone);
        if !self.builtin_shell.is_ambient() {
            self.rest_settles();
            self.backend_data.set_dpms(true);
            return;
        }
        if was_alone {
            self.backend_data.rest_refresh(&[], false);
            self.backend_data.set_dpms(true);
        }
        self.rest_goes(self.lit_look(), rest::LIGHTS_UP);
    }

    /// Everything off now, without the clock.
    pub(crate) fn dark_at_once(&mut self) {
        self.backend_data.set_dpms(false);
        self.rest_settles();
    }

    /// The clock fades, then the screen is off.
    fn clock_leaves(&mut self) {
        self.rest_goes(Look { veil: 1.0, clock: 0.0, settled: 1.0, light: 0.0 }, LEAVES);
    }

    /// No clock, no movement, the light as it was.
    fn rest_settles(&mut self) {
        if let Some(t) = self.always_on.rest_timer.take() {
            self.handle.remove(t);
        }
        self.backend_data.rest_refresh(&[], false);
        self.builtin_shell.set_ambient(None);
        self.builtin_shell.rest = Default::default();
        if let Some(b) = self.idle.rest_backlight.take() {
            b.write(b.raw);
            let _ = std::fs::remove_file(light_note());
        }
        self.sync_auto_light();
        self.light_is_back();
    }

    /// The light is the clock's from here on; the level to come back to is noted.
    pub(crate) fn borrow_light(&mut self, light: Option<Backlight>) {
        if let Some(b) = &light {
            let _ = std::fs::write(light_note(), b.raw.to_string());
        }
        self.idle.rest_backlight = light;
    }

    fn rest_goes(&mut self, to: Look, length: Duration) {
        if !self.wm.animations_enabled() {
            self.builtin_shell.rest.stand(to);
            self.rest_light();
            self.rest_arrives();
            return;
        }
        self.builtin_shell.rest.go(to, length);
        self.mark_dirty();
        if self.always_on.rest_timer.is_some() {
            return;
        }
        let timer = self.handle.insert_source(Timer::from_duration(REST_TICK), |_, _, state| {
            state.rest_light();
            if state.builtin_shell.rest.moves_picture() {
                state.mark_dirty();
            }
            if !state.builtin_shell.rest.is_over() {
                return TimeoutAction::ToDuration(REST_TICK);
            }
            state.always_on.rest_timer = None;
            state.rest_arrives();
            TimeoutAction::Drop
        });
        match timer {
            Ok(t) => self.always_on.rest_timer = Some(t),
            Err(err) => {
                warn!("Always-on screen: {err}");
                self.builtin_shell.rest.stand(to);
                self.rest_arrives();
            }
        }
    }

    /// Writes the light of this moment.
    fn rest_light(&mut self) {
        if let Some(b) = &self.idle.rest_backlight {
            b.write((self.builtin_shell.rest.look().light.round() as u64).max(1));
        }
    }

    fn rest_arrives(&mut self) {
        self.builtin_shell.rest.arrive();
        if !self.idle.is_screen_off() {
            self.rest_settles();
        } else if self.builtin_shell.is_ambient() && !self.clock_is_shown() {
            self.dark_at_once();
        } else if self.builtin_shell.is_ambient() && !std::mem::replace(&mut self.builtin_shell.rest.alone, true) {
            let keep = self.always_on_outputs();
            self.backend_data.set_dpms_keeping(&keep);
            self.backend_data.rest_refresh(&keep, true);
            self.builtin_shell.redraw_ambient();
        }
        self.mark_dirty();
    }

    /// The clock moved on, something came, the charger was plugged: the resting screen follows.
    pub(crate) fn refresh_always_on(&mut self) {
        if !self.idle.is_screen_off() || self.idle.is_forced_dark() {
            return;
        }
        if self.on_mains() != self.always_on.on_mains {
            self.always_on.over = false;
            self.clock_time_begins();
        }
        let shown = self.clock_is_shown();
        if self.always_on_wanted() != shown {
            if shown {
                self.clock_leaves();
                return;
            }
            if self.builtin_shell.is_ambient() {
                self.rest_goes(self.rest_look(), rest::DARKENS);
                return;
            }
            // Out of the dark: the clock alone, in its own light.
            self.borrow_light(Backlight::now());
            self.always_on.lit_for = self.always_on.lux;
            let look = self.rest_look();
            self.builtin_shell.rest.stand(Look { clock: 0.0, ..look });
            self.rest_light();
            let view = self.always_on_view();
            self.builtin_shell.set_ambient(Some(view));
            self.builtin_shell.rest.alone = true;
            let keep = self.always_on_outputs();
            self.backend_data.set_dpms_keeping(&keep);
            self.rest_goes(look, rest::DARKENS);
            self.ask_weather();
            self.sync_auto_light();
        } else if shown {
            self.ask_weather();
            let view = self.always_on_view();
            if self.builtin_shell.set_ambient(Some(view)) {
                self.mark_dirty();
            }
            let look = self.rest_look();
            if look != self.builtin_shell.rest.target() {
                self.rest_goes(look, rest::DARKENS);
            }
        }
    }

    /// The light around has changed while the screen rests.
    pub(crate) fn light_around_rest(&mut self) {
        let a = &self.wm.settings.always_on;
        if !a.adapt || !self.builtin_shell.is_ambient() || !self.idle.is_screen_off() {
            return;
        }
        let level = |lux| rest::brightness(a.brightness, lux);
        let ratio = level(self.always_on.lux) / level(self.always_on.lit_for).max(0.0001);
        if (0.8..=1.25).contains(&ratio) {
            return;
        }
        self.always_on.lit_for = self.always_on.lux;
        self.rest_goes(self.rest_look(), rest::FOLLOWS);
    }

    /// Settings were written: while the slider of the resting light moves, the screen shows it.
    pub(crate) fn always_on_settings_changed(&mut self) {
        let level = self.wm.settings.always_on.brightness;
        let moved = self.always_on.slider.replace(level).is_some_and(|l| l != level);
        if moved && !self.idle.is_screen_off() && !self.builtin_shell.rest.is_going() {
            self.preview_rest_light();
        }
        self.sync_feeling();
        self.sync_lift();
        self.refresh_always_on();
    }

    fn preview_rest_light(&mut self) {
        let before = match self.always_on.preview.take() {
            Some((b, t)) => {
                self.handle.remove(t);
                b
            }
            None => match Backlight::now() {
                Some(b) => b,
                None => return,
            },
        };
        let a = &self.wm.settings.always_on;
        before.write((before.max as f32 * rest::brightness(a.brightness, self.always_on.lux.filter(|_| a.adapt))).max(1.0) as u64);
        let timer = self.handle.insert_source(Timer::from_duration(PREVIEW), |_, _, state| {
            if let Some((b, _)) = state.always_on.preview.take() {
                b.write(b.raw);
            }
            TimeoutAction::Drop
        });
        match timer {
            Ok(t) => self.always_on.preview = Some((before, t)),
            Err(_) => before.write(before.raw),
        }
    }

    pub(crate) fn end_light_preview(&mut self) {
        if let Some((b, t)) = self.always_on.preview.take() {
            self.handle.remove(t);
            b.write(b.raw);
            self.light_is_back();
        }
    }

    /// The backlight is not at the level of the interface now.
    pub(crate) fn light_is_borrowed(&self) -> bool {
        self.always_on.preview.is_some() || self.idle.rest_backlight.is_some() || self.idle.fade_backlight.is_some()
    }

    /// What the resting screen would show now.
    pub fn always_on_view(&self) -> AmbientView {
        let s = &self.wm.settings;
        let a = &s.always_on;
        let now = favor_shell::clock::now(&s.locale.timezone);
        let st = self.builtin_shell.system_status();
        let mut v = AmbientView {
            face: AlwaysOnFace::ALL.iter().position(|f| *f == a.face).unwrap_or(0) as i32,
            tinted: a.tinted,
            weather: -1,
            battery: st.battery.filter(|_| a.battery).map_or(-1, |b| i32::from(b.min(100))),
            charging: st.plugged,
            flash: self.builtin_shell.ambient_flash(),
            ..Default::default()
        };
        v.set_time(&favor_shell::clock::time_text(&now, s.panel.clock_24h, false), now.hour * 60 + now.minute);
        if a.date {
            let d = favor_shell::clock::long_date(&now, &s.locale.language);
            let mut c = d.chars();
            v.date = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
        }
        if let (Some(city), Some((w, place, at))) = (a.weather_city(), &self.always_on.weather) {
            if at.elapsed() < WEATHER_OLD && place == city {
                (v.weather, v.temperature) = (sky_index(w.sky), w.text(a.fahrenheit));
            }
        }
        // Anyone passing by sees this screen: the rules of the lock screen hold here.
        let prefs = &s.notifications;
        if a.notifications && prefs.lock_screen != LockNotes::Off {
            let notes = self.builtin_shell.unread_notes().into_iter().filter(|n| prefs.rule(&n.app).lock_screen).collect::<Vec<_>>();
            if prefs.lock_screen == LockNotes::Full {
                if let Some(n) = notes.first() {
                    (v.title, v.body) = (n.summary.clone(), n.body.lines().next().unwrap_or_default().to_string());
                }
            }
            v.programs = by_program(notes);
            v.programs.truncate(MAX_PROGRAMS);
        }
        v
    }

    /// Asks for the weather in the background when it is wanted and the last answer is old.
    fn ask_weather(&mut self) {
        let s = &self.wm.settings;
        let Some(city) = s.always_on.weather_city().map(str::to_string) else { return };
        let fresh = self.always_on.weather.as_ref().is_some_and(|(_, p, at)| *p == city && at.elapsed() < WEATHER_EVERY);
        let waiting = self.always_on.asked.as_ref().is_some_and(|(p, at)| *p == city && at.elapsed() < WEATHER_RETRY);
        if fresh || waiting {
            return;
        }
        let zone = favor_ui::zones::coords(&s.locale.timezone);
        let language = s.locale.language.clone();
        let known = self.always_on.found.as_ref().filter(|(p, ..)| *p == city).map(|(_, a, o)| (*a, *o));
        if self.always_on.news.is_none() {
            let (tx, rx) = channel::channel();
            let source = self.handle.insert_source(rx, |evt, _, state| {
                if let channel::Event::Msg((city, at, answer)) = evt {
                    state.weather_came(city, at, answer);
                }
            });
            if let Err(err) = source {
                return warn!("Weather: {err}");
            }
            self.always_on.news = Some(tx);
        }
        let Some(tx) = self.always_on.news.clone() else { return };
        self.always_on.asked = Some((city.clone(), Instant::now()));
        let asked = std::thread::Builder::new().name("weather".into()).spawn(move || {
            let place = match known {
                Some(p) => Ok(p),
                None if city.is_empty() => zone.ok_or_else(|| "the place of the time zone is not known".to_string()),
                None => weather::find_place(&city, &language)
                    .and_then(|p| p.map(|(_, a, o)| (a, o)).ok_or_else(|| "no such place".to_string())),
            };
            let answer = place.as_ref().map_err(Clone::clone).and_then(|(a, o)| weather::now_at(*a, *o));
            let _ = tx.send((city, place.ok(), answer));
        });
        if let Err(err) = asked {
            warn!("Weather: {err}");
        }
    }

    fn weather_came(&mut self, city: String, at: Option<(f64, f64)>, answer: Result<Weather, String>) {
        if let Some((a, o)) = at {
            self.always_on.found = Some((city.clone(), a, o));
        }
        match answer {
            Ok(w) => self.always_on.weather = Some((w, city, Instant::now())),
            Err(err) => return warn!("Weather: {err}"),
        }
        self.refresh_always_on();
    }

    /// The screen rests; first there is time for a second press.
    fn power_rests(&mut self) {
        let waited = self.always_on.power_last.map_or(POWER_TWICE, |t| t.elapsed());
        let left = POWER_TWICE.saturating_sub(waited);
        if !self.wm.settings.desktop.power_camera || left.is_zero() {
            self.lock_builtin_session();
            return self.screen_to_rest();
        }
        let rest = self.handle.insert_source(Timer::from_duration(left), |_, _, state| {
            state.always_on.power_rests = None;
            state.lock_builtin_session();
            state.screen_to_rest();
            TimeoutAction::Drop
        });
        match rest {
            Ok(t) => self.always_on.power_rests = Some(t),
            Err(err) => {
                warn!("Power button: {err}");
                self.lock_builtin_session();
                self.screen_to_rest();
            }
        }
    }

    pub(crate) fn power_is_down(&self) -> bool {
        self.always_on.power_hold.is_some()
    }

    /// The press was part of something else: letting go does nothing.
    pub(crate) fn power_press_is_spent(&mut self) {
        self.always_on.power_last = None;
        self.always_on.power_woke = false;
        for t in [self.always_on.power_hold.take(), self.always_on.power_rests.take()].into_iter().flatten() {
            self.handle.remove(t);
        }
    }

    /// Two presses of the power button (`GestureLauncherService`). A locked screen lets in first.
    fn camera_at_once(&mut self) {
        self.feel(crate::feel::Feel::Go);
        if self.is_session_locked() {
            if let Some(lock) = self.builtin_shell.lock_screen_mut() {
                lock.ask_for_camera();
            }
            self.mark_dirty();
        } else {
            self.spawn_shell_command(&["favor-camera".to_string()]);
        }
    }

    /// A tablet or a phone: a short press puts the screen to rest and locks, a long one opens the
    /// power menu. A press on a resting screen only wakes it.
    pub(crate) fn power_button(&mut self, pressed: bool) {
        if let Some(t) = self.always_on.power_hold.take() {
            self.handle.remove(t);
            if !pressed && !std::mem::take(&mut self.always_on.power_woke) {
                self.power_rests();
            }
            return;
        }
        if !pressed || self.power_joins_volume() {
            return;
        }
        let quick = self.always_on.power_last.replace(Instant::now()).is_some_and(|t| t.elapsed() < POWER_TWICE);
        if quick && self.wm.settings.desktop.power_camera {
            self.always_on.power_last = None;
            if let Some(t) = self.always_on.power_rests.take() {
                self.handle.remove(t);
            }
            return self.camera_at_once();
        }
        self.always_on.power_woke = self.idle.just_woken() || self.silence_call();
        let hold = self.handle.insert_source(Timer::from_duration(POWER_HOLD), |_, _, state| {
            state.always_on.power_hold = None;
            state.toggle_power_menu();
            crate::ipc::broadcast_event(state, "power-menu");
            TimeoutAction::Drop
        });
        match hold {
            Ok(t) => self.always_on.power_hold = Some(t),
            Err(err) => warn!("Power button: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_once_with_their_number() {
        let note = |id: u32, app: &str| NotifyNote { id, app: app.into(), ..Default::default() };
        let (a, b, c) = (note(3, "Mail"), note(2, "Chat"), note(1, "Mail"));
        let rows = by_program(vec![&a, &b, &c]);
        assert_eq!(rows.iter().map(|(n, k)| (n.id, *k)).collect::<Vec<_>>(), [(3, 2), (2, 1)]);
    }
}
