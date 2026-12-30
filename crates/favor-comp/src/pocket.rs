//! A phone or a tablet with a dark screen sleeps for real after a minute, connected to Wi-Fi: what
//! is addressed to it wakes it, programs get a few seconds to take their news and show them, then
//! it sleeps again. A computer does the same from the time it goes to sleep, when its owner chose
//! to stay connected; otherwise it sleeps until somebody wakes it.
//!
//! Where the Wi-Fi adapter turns out not to keep its connection, a dark screen alone does not put
//! the device to sleep: nothing could reach it. It then sleeps after the time chosen in Settings.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use smithay::reexports::calloop::{channel, timer::{TimeoutAction, Timer}, RegistrationToken};
use tracing::{info, warn};

use crate::state::{Backend, FavorState};
use crate::watchdog::SCREEN_DARK;

/// From the screen going dark.
const AFTER_DARK: Duration = Duration::from_secs(60);
/// Programs take what the network has brought.
const AFTER_CALL: Duration = Duration::from_secs(10);
/// The connection is made anew first, which alone takes some ten seconds.
const AFTER_LOSS: Duration = Duration::from_secs(30);
/// A notification came: its sound and its light run out.
const AFTER_NEWS: Duration = Duration::from_secs(15);
/// Something plays or a program holds it awake: asked again.
const LATER: Duration = Duration::from_secs(60);
/// The longest sleep in one piece: connections and the address in the network are renewed.
const LONGEST: i64 = 30 * 60;
/// Without a network: look for one again.
const LOOK_AGAIN: i64 = 15 * 60;
/// Until the connection has lasted through a sleep once.
const TRIAL: i64 = 60;
/// The adapter let go of the connection so many times in a row, though it was to keep it.
const REFUSALS: u32 = 2;
const CLOCK_CHIP: &str = "/sys/class/rtc/rtc0/wakealarm";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wifi {
    /// As it was before the sleep.
    Same,
    /// It was to stay connected, and the adapter did not keep it.
    Refused,
    /// Let go of, or lost on the side of the network.
    Lost,
}

impl Wifi {
    /// A network that goes away wakes the device at once: a sleep to its end without a connection
    /// began without one. The adapter's own count of calls says little then: some count the way back.
    fn after(losses: bool, armed: bool, adapter_called: bool, to_the_end: bool) -> Self {
        match losses {
            false => Self::Same,
            true if armed && (to_the_end || !adapter_called) => Self::Refused,
            true => Self::Lost,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slept {
    /// Back from a sleep of so many seconds. `called`: the network or the clock did it. `armed`:
    /// Wi-Fi was to stay connected.
    Woke { secs: i64, called: bool, armed: bool, wifi: Wifi },
    /// Not now: sound plays, or something happened on the way.
    Busy,
}

#[derive(Debug, Default)]
pub struct Pocket {
    timer: Option<RegistrationToken>,
    back: Option<channel::Sender<Slept>>,
    /// The sleep was asked for in the power menu: also while charging.
    asked: bool,
    /// On the way to sleep, or asleep.
    going: bool,
    keeping: Keeping,
}

/// Whether Wi-Fi stays connected in the sleep of this device, as its sleeps have shown.
#[derive(Debug, Default)]
struct Keeping {
    proven: bool,
    refusals: u32,
}

impl Keeping {
    /// `true`: that it does not has just become clear.
    fn learn(&mut self, armed: bool, wifi: Wifi) -> bool {
        match wifi {
            Wifi::Same if armed => *self = Self { proven: true, refusals: 0 },
            Wifi::Refused => self.refusals += 1,
            _ => {}
        }
        wifi == Wifi::Refused && self.refusals == REFUSALS
    }
}

/// The kernel of this device sleeps with its clock running (`s2idle`), and it is carried around.
fn is_pocket_device() -> bool {
    static IS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS.get_or_init(|| std::fs::read_to_string("/sys/power/mem_sleep").is_ok_and(|s| s.contains("[s2idle]")) && favor_sys::wifi_wake::handheld())
}

/// When the device last came back from a sleep, by [`boot_secs`].
static BACK_AT: AtomicI64 = AtomicI64::new(i64::MIN);
/// Bluetooth devices and the network need so long to be there again.
const SETTLES: i64 = 10;

/// Nobody is to hear what comes and goes with the sleep: Bluetooth lets go of everything on the way
/// to it and connects anew after, a pen every time the network has woken a dark device.
pub(crate) fn comes_and_goes_unheard() -> bool {
    unheard(is_pocket_device() && SCREEN_DARK.load(Ordering::Relaxed), BACK_AT.load(Ordering::Relaxed), boot_secs())
}

fn unheard(dark: bool, back_at: i64, now: i64) -> bool {
    dark || now.saturating_sub(back_at) < SETTLES
}

/// How long to sleep at most, with the next reminder of the calendar in `reminder` seconds.
fn longest(connected: bool, proven: bool, reminder: Option<i64>) -> i64 {
    let most = match (connected, proven) {
        (true, true) => LONGEST,
        (true, false) => TRIAL,
        (false, _) => LOOK_AGAIN,
    };
    reminder.map_or(most, |s| s.clamp(5, most))
}

fn next_reminder() -> Option<i64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let old = favor_calendar::CalendarStore::legacy_path(&favor_config::favor_root());
    let store = favor_calendar::CalendarStore::load(&favor_calendar::CalendarStore::default_path(), Some(&old)).ok()?;
    store.next_alert_after(now).map(|at| at - now)
}

pub(crate) fn boot_secs() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: fills the structure given.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    t.tv_sec
}

/// Runs aside; returns once the device is awake again.
fn sleep_now(stay_connected: bool, proven: bool) -> Slept {
    if crate::background::audio_react::is_something_playing() {
        return Slept::Busy;
    }
    // Everything that wakes the device from here on ends the attempt: a press of the power button
    // on the way must not be slept over.
    let count = std::fs::read_to_string("/sys/power/wakeup_count").unwrap_or_default();
    let connected = if stay_connected {
        favor_sys::wifi_wake::arm()
    } else {
        favor_sys::wifi_wake::disarm();
        false
    };
    let _ = std::fs::write(CLOCK_CHIP, "0");
    let most = longest(connected, proven, next_reminder());
    if let Err(err) = std::fs::write(CLOCK_CHIP, format!("+{most}")) {
        warn!("Sleep: the clock chip takes no alarm: {err}");
    }
    let (asleep, calls, losses) = (boot_secs(), favor_sys::wifi_wake::calls(), favor_sys::wifi_wake::losses());
    let slept = SCREEN_DARK.load(Ordering::Relaxed)
        && std::fs::write("/sys/power/wakeup_count", count.trim()).is_ok()
        && std::fs::write("/sys/power/state", "mem").is_ok();
    let _ = std::fs::write(CLOCK_CHIP, "0");
    if !slept {
        return Slept::Busy;
    }
    BACK_AT.store(boot_secs(), Ordering::Relaxed);
    let secs = boot_secs() - asleep;
    let adapter = favor_sys::wifi_wake::called(calls);
    let wifi = Wifi::after(favor_sys::wifi_wake::losses() != losses, connected, adapter, secs >= most);
    Slept::Woke { secs, called: secs >= most || adapter, armed: connected, wifi }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The network may wake the device: as chosen in Settings → Power, by itself only what is
    /// carried around. Not while no notification would be shown anyway.
    fn pocket_stays_connected(&self) -> bool {
        let quiet = self.builtin_shell.system_status().dnd && self.wm.settings.notifications.important_apps.is_empty();
        !quiet && self.wm.settings.power.connected_sleep.unwrap_or_else(favor_sys::wifi_wake::handheld)
    }

    /// To stay connected is wanted, but this device cannot: it sleeps only when told to, or after
    /// the time chosen in Settings.
    fn pocket_would_miss_calls(&self) -> bool {
        self.pocket_stays_connected() && favor_sys::wifi_wake::refused()
    }

    /// The screen went dark, or lit up.
    pub(crate) fn pocket_dark_changed(&mut self, dark: bool) {
        self.pocket.asked = false;
        if dark && is_pocket_device() && !self.pocket_would_miss_calls() {
            self.pocket_sleep_in(AFTER_DARK);
        } else if let Some(t) = self.pocket.timer.take() {
            self.handle.remove(t);
        }
    }

    pub(crate) fn pocket_has_news(&mut self) {
        if self.pocket.timer.is_some() {
            self.pocket_sleep_in(AFTER_NEWS);
        }
    }

    /// «Sleep» in the power menu. `false`: this device sleeps the way of a computer.
    pub(crate) fn pocket_asked_to_sleep(&mut self) -> bool {
        if !is_pocket_device() && self.wm.settings.power.connected_sleep != Some(true) {
            return false;
        }
        self.screen_off_now();
        self.pocket.asked = true;
        self.pocket_sleep_in(Duration::from_secs(1));
        true
    }

    fn pocket_sleep_in(&mut self, time: Duration) {
        if let Some(t) = self.pocket.timer.take() {
            self.handle.remove(t);
        }
        let timer = self.handle.insert_source(Timer::from_duration(time), |_, _, state| {
            state.pocket.timer = None;
            state.pocket_goes_to_sleep();
            TimeoutAction::Drop
        });
        match timer {
            Ok(t) => self.pocket.timer = Some(t),
            Err(err) => warn!("Sleep: {err}"),
        }
    }

    fn pocket_may_sleep(&mut self) -> bool {
        self.sync_idle_inhibitors();
        // Zero: on mains, kept awake, or «Never» in Settings → Power.
        self.idle.is_screen_off() && !self.idle.is_inhibited() && !self.is_remote_help_active() && (self.pocket.asked || self.idle_sleep_minutes() > 0) && !self.resting_screen_listens() && !self.calls.going()
    }

    fn pocket_goes_to_sleep(&mut self) {
        if self.pocket.going || !self.idle.is_screen_off() {
            return;
        }
        if !self.pocket_may_sleep() {
            return self.pocket_sleep_in(LATER);
        }
        let Some(back) = self.pocket_back() else { return };
        let connected = self.pocket_stays_connected() && !favor_sys::wifi_wake::refused();
        let proven = self.pocket.keeping.proven;
        self.pocket.going = true;
        let thread = std::thread::Builder::new().name("favor-sleep".into()).spawn(move || {
            let _ = back.send(sleep_now(connected, proven));
        });
        if let Err(err) = thread {
            self.pocket.going = false;
            warn!("Sleep: {err}");
        }
    }

    fn pocket_back(&mut self) -> Option<channel::Sender<Slept>> {
        if self.pocket.back.is_none() {
            let (tx, rx) = channel::channel();
            let source = self.handle.insert_source(rx, |event, _, state| {
                let channel::Event::Msg(slept) = event else { return };
                state.pocket.going = false;
                if let Slept::Woke { armed, wifi, .. } = slept {
                    if state.pocket.keeping.learn(armed, wifi) {
                        warn!("Sleep: the Wi-Fi adapter does not keep its connection, a dark screen alone puts nothing to sleep any more");
                        favor_sys::wifi_wake::note_refused();
                    }
                }
                if !state.idle.is_screen_off() {
                    return;
                }
                match slept {
                    // The lid or the button of a computer, whose press is not always told.
                    Slept::Woke { called: false, .. } if !is_pocket_device() => state.notify_user_activity(),
                    Slept::Woke { secs, called, wifi, .. } => {
                        info!(secs, called, ?wifi, "Woken with the screen dark");
                        if state.pocket.asked || !state.pocket_would_miss_calls() {
                            state.pocket_sleep_in(if wifi == Wifi::Same { AFTER_CALL } else { AFTER_LOSS });
                        }
                    }
                    Slept::Busy => state.pocket_sleep_in(LATER),
                }
            });
            match source {
                Ok(_) => self.pocket.back = Some(tx),
                Err(err) => warn!("Sleep: {err}"),
            }
        }
        self.pocket.back.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_back_after_a_sleep_makes_no_sound() {
        assert!(unheard(true, i64::MIN, 500), "dark");
        assert!(unheard(false, 495, 500), "a pen connects again");
        assert!(!unheard(false, 400, 500));
        assert!(!unheard(false, i64::MIN, 500), "it has not slept yet");
    }

    #[test]
    fn a_reminder_wakes_in_time() {
        assert_eq!(longest(true, true, None), LONGEST);
        assert_eq!(longest(true, false, None), TRIAL, "it has yet to show that it stays connected");
        assert_eq!(longest(false, false, None), LOOK_AGAIN);
        assert_eq!(longest(true, true, Some(90)), 90);
        assert_eq!(longest(true, true, Some(-3)), 5, "due now: only a moment");
        assert_eq!(longest(true, true, Some(86_400)), LONGEST);
    }

    #[test]
    fn an_adapter_that_drops_the_connection_is_found_out() {
        let refused = Wifi::after(true, true, false, false);
        assert_eq!(Wifi::after(true, true, true, true), Wifi::Refused, "as on the TB323FU: woken by the clock, the adapter counts all the same");
        assert_eq!(refused, Wifi::Refused);
        let mut k = Keeping::default();
        assert!(!k.learn(true, refused), "once may be chance");
        assert!(!k.learn(true, Wifi::after(true, true, true, false)), "the access point went away, and the adapter said so");
        assert!(!k.learn(false, Wifi::after(true, false, false, true)), "it was not asked to stay");
        assert!(k.learn(true, refused));
        assert!(!k.learn(true, refused), "told once");
        let mut good = Keeping::default();
        good.learn(true, refused);
        good.learn(true, Wifi::after(false, true, true, false));
        assert!(good.proven && !good.learn(true, refused), "it lasted in between");
        assert!(!Keeping::default().proven && !{ let mut k = Keeping::default(); k.learn(false, Wifi::Same); k.proven }, "without Wi-Fi nothing is proven");
    }
}
