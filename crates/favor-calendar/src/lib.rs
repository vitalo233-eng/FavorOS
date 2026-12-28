//! FavorOS Calendar: events that repeat, all-day events, time zones with daylight saving, reminders
//! that fire, `.ics` import and export (`favor-calendar`).
//!
//! The data is one TOML file in the person's data folder. The file of the first versions
//! (`<favor_root>/calendar.toml`) is read when the new one does not exist yet and is never touched.
//! Time zones come from the system's tz database through libc, so daylight saving is the system's.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- dates and zones

/// A calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ymd {
    pub y: i32,
    pub m: u32,
    pub d: u32,
}

impl Ymd {
    pub fn parse(s: &str) -> Option<Ymd> {
        let mut it = s.trim().split('-');
        let y: i32 = it.next()?.parse().ok()?;
        let m: u32 = it.next()?.parse().ok()?;
        let d: u32 = it.next()?.parse().ok()?;
        if it.next().is_some() || !(1..=9999).contains(&y) || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
            return None;
        }
        Some(Ymd { y, m, d })
    }

    pub fn text(self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }

    /// Days since 1970-01-01.
    pub fn days(self) -> i64 {
        // Howard Hinnant's civil-from-days, the other way round.
        let y = if self.m <= 2 { self.y as i64 - 1 } else { self.y as i64 };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (self.m as i64 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + self.d as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub fn from_days(z: i64) -> Ymd {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Ymd { y: (if m <= 2 { y + 1 } else { y }) as i32, m, d }
    }

    /// 0 = Monday … 6 = Sunday.
    pub fn weekday(self) -> u32 {
        (self.days() + 3).rem_euclid(7) as u32
    }

    pub fn add_days(self, n: i64) -> Ymd {
        Ymd::from_days(self.days() + n)
    }
}

pub fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        _ => 28,
    }
}

/// "HH:MM" to minutes since midnight.
pub fn parse_hm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60 && h.to_string().len() <= 2 && m.to_string().len() <= 2).then_some(h * 60 + m)
}

pub fn hm_text(min: u32) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

extern "C" {
    fn tzset();
}

static TZ_LOCK: Mutex<()> = Mutex::new(());
static VIEWER_ZONE: Mutex<String> = Mutex::new(String::new());

/// The zone the person's clock shows (Settings); empty = the system's own.
pub fn set_viewer_zone(zone: &str) {
    *VIEWER_ZONE.lock().unwrap_or_else(|e| e.into_inner()) = if zone.is_empty() || zone_exists(zone) { zone.to_string() } else { String::new() };
}

pub fn viewer_zone() -> String {
    VIEWER_ZONE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Is this a zone of the system's tz database (`Europe/Kyiv`, `UTC`)?
pub fn zone_exists(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.contains("..")
        && !zone.starts_with('/')
        && zone.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
        && Path::new("/usr/share/zoneinfo").join(zone).is_file()
}

/// Runs `f` with the process zone set to `zone` (empty = the viewer's), then puts the viewer's back.
fn with_zone<R>(zone: &str, f: impl FnOnce() -> R) -> R {
    let _g = TZ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let viewer = viewer_zone();
    let set = |z: &str| {
        if z.is_empty() {
            std::env::remove_var("TZ");
        } else {
            std::env::set_var("TZ", z);
        }
        // SAFETY: plain libc call; the lock above keeps the environment to this thread.
        unsafe { tzset() };
    };
    let use_zone = if zone.is_empty() || !zone_exists(zone) { viewer.as_str() } else { zone };
    set(use_zone);
    let r = f();
    set(&viewer);
    r
}

/// Instant of a wall-clock time in `zone` (empty = the viewer's). A time that does not exist
/// (the hour skipped when clocks go forward) is moved forward; a repeated one is the first.
pub fn instant_at(date: Ymd, minutes: u32, zone: &str) -> i64 {
    with_zone(zone, || {
        // SAFETY: tm is plain data; mktime only reads and normalises it.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = date.y - 1900;
        tm.tm_mon = date.m as i32 - 1;
        tm.tm_mday = date.d as i32;
        tm.tm_hour = (minutes / 60) as i32;
        tm.tm_min = (minutes % 60) as i32;
        tm.tm_isdst = -1;
        unsafe { libc::mktime(&mut tm) as i64 }
    })
}

/// Date and minutes of an instant in `zone` (empty = the viewer's).
pub fn local_at(unix: i64, zone: &str) -> (Ymd, u32) {
    with_zone(zone, || {
        let t = unix as libc::time_t;
        // SAFETY: localtime_r writes into our tm.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&t, &mut tm) };
        (Ymd { y: tm.tm_year + 1900, m: tm.tm_mon as u32 + 1, d: tm.tm_mday as u32 }, tm.tm_hour as u32 * 60 + tm.tm_min as u32)
    })
}

/// Offset from UTC in minutes of `zone` at `unix`, daylight saving included.
pub fn offset_minutes(unix: i64, zone: &str) -> i32 {
    let (d, m) = local_at(unix, zone);
    let local = d.days() * 86_400 + m as i64 * 60;
    ((local - unix.div_euclid(60) * 60) / 60) as i32
}

// ---------------------------------------------------------------- model

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recurrence {
    #[default]
    None,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

fn yes() -> bool {
    true
}
fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarEvent {
    pub id: String,
    pub title: String,
    /// First day, `YYYY-MM-DD`, in the event's zone.
    pub date: String,
    /// `HH:MM`, 24 hours.
    pub start_time: String,
    pub end_time: String,
    pub location: String,
    pub recurrence: Recurrence,
    /// Minutes before the start (all-day: before 09:00 of the day).
    pub reminder_mins: u32,
    /// Remind at all.
    #[serde(default = "yes")]
    pub remind: bool,
    pub all_day: bool,
    /// Last day (inclusive) of an all-day event of several days, or of a timed one that passes midnight.
    pub end_date: String,
    /// Zone id (`Europe/Berlin`, `UTC`); empty = the time of the person's own clock.
    pub tz: String,
    #[serde(default = "one")]
    pub interval: u32,
    /// Weekly repeat on these days, 0 = Monday.
    pub by_day: Vec<u8>,
    /// Last day of the repeat, `YYYY-MM-DD`; empty = never.
    pub until: String,
    /// Number of occurrences; 0 = no limit.
    pub count: u32,
    /// Days (in the event's zone) of the repeat that were removed.
    pub exdates: Vec<String>,
    pub notes: String,
    /// UID of the `.ics` it came from.
    pub uid: String,
}

impl Default for CalendarEvent {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            date: String::new(),
            start_time: "09:00".into(),
            end_time: "10:00".into(),
            location: String::new(),
            recurrence: Recurrence::None,
            reminder_mins: 15,
            remind: true,
            all_day: false,
            end_date: String::new(),
            tz: String::new(),
            interval: 1,
            by_day: Vec::new(),
            until: String::new(),
            count: 0,
            exdates: Vec::new(),
            notes: String::new(),
            uid: String::new(),
        }
    }
}

impl CalendarEvent {
    fn start_day(&self) -> Option<Ymd> {
        Ymd::parse(&self.date)
    }

    fn end_day(&self) -> Option<Ymd> {
        Ymd::parse(&self.end_date).or_else(|| self.start_day())
    }

    /// What is wrong with the event, in a plain sentence; `None` when it is fine.
    pub fn problem(&self) -> Option<&'static str> {
        if self.title.trim().is_empty() {
            return Some("title");
        }
        let (Some(start), Some(end)) = (self.start_day(), self.end_day()) else { return Some("date") };
        if !self.all_day {
            let (Some(s), Some(e)) = (parse_hm(&self.start_time), parse_hm(&self.end_time)) else { return Some("time") };
            if end < start || (end == start && e < s) {
                return Some("end");
            }
        } else if end < start {
            return Some("end");
        }
        if !self.until.is_empty() && Ymd::parse(&self.until).is_none() {
            return Some("until");
        }
        if !self.tz.is_empty() && !zone_exists(&self.tz) {
            return Some("zone");
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReminderItem {
    pub id: String,
    pub title: String,
    /// `YYYY-MM-DD HH:MM` of the person's clock; older files may hold free text, which is shown
    /// but cannot ring.
    pub due: String,
    pub done: bool,
}

impl Default for ReminderItem {
    fn default() -> Self {
        Self { id: String::new(), title: String::new(), due: String::new(), done: false }
    }
}

impl ReminderItem {
    pub fn due_instant(&self) -> Option<i64> {
        let (d, t) = self.due.trim().split_once(' ')?;
        Some(instant_at(Ymd::parse(d)?, parse_hm(t)?, ""))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldClock {
    pub city: String,
    /// Zone id; the clocks of the first versions had only an offset (`utc_offset_mins`).
    pub zone: String,
    pub utc_offset_mins: i32,
}

impl Default for WorldClock {
    fn default() -> Self {
        Self { city: String::new(), zone: String::new(), utc_offset_mins: 0 }
    }
}

impl WorldClock {
    /// Time and offset of the clock at `unix`.
    pub fn now(&self, unix: i64) -> (u32, i32) {
        if zone_exists(&self.zone) {
            let (_, m) = local_at(unix, &self.zone);
            (m, offset_minutes(unix, &self.zone))
        } else {
            let shifted = unix + self.utc_offset_mins as i64 * 60;
            ((shifted.rem_euclid(86_400) / 60) as u32, self.utc_offset_mins)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarStore {
    pub events: Vec<CalendarEvent>,
    pub reminders: Vec<ReminderItem>,
    pub world_clocks: Vec<WorldClock>,
    pub next_id: u64,
}

impl Default for CalendarStore {
    fn default() -> Self {
        Self { events: Vec::new(), reminders: Vec::new(), world_clocks: Vec::new(), next_id: 1 }
    }
}

/// An event or a repeat of it, placed on the person's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub event_id: String,
    pub title: String,
    pub location: String,
    pub all_day: bool,
    pub start: i64,
    pub end: i64,
    /// Day it begins, on the person's clock (all-day: the event's own day).
    pub date: Ymd,
    /// Last day it covers (all-day events of several days).
    pub last_date: Ymd,
    pub start_min: u32,
    pub end_min: u32,
    pub repeats: bool,
    /// Day of this one in the event's own zone: what `exdates` holds.
    pub rule_date: Ymd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// Unique for the occurrence, so that it rings once.
    pub key: String,
    pub title: String,
    pub body: String,
    pub at: i64,
}

impl CalendarStore {
    /// `<data>/favor-calendar/calendar.toml` of the person.
    pub fn default_path() -> PathBuf {
        favor_config::user_data_dir().join("favor-calendar").join("calendar.toml")
    }

    /// The file of the first versions.
    pub fn legacy_path(favor_root: &Path) -> PathBuf {
        favor_root.join("calendar.toml")
    }

    /// Reads the file; if it is not there, the file of the first versions. A file that cannot be
    /// read is an error, not an empty calendar: saving over it would lose it.
    pub fn load(path: &Path, legacy: Option<&Path>) -> io::Result<Self> {
        let raw = match fs::read_to_string(path) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => match legacy.and_then(|l| fs::read_to_string(l).ok()) {
                Some(r) => r,
                None => return Ok(Self::fresh()),
            },
            Err(e) => return Err(e),
        };
        let mut s: CalendarStore = toml::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        s.upgrade();
        Ok(s)
    }

    fn fresh() -> Self {
        let mut s = CalendarStore::default();
        for (city, zone) in [("Kyiv", "Europe/Kyiv"), ("London", "Europe/London"), ("New York", "America/New_York"), ("Tokyo", "Asia/Tokyo")] {
            s.world_clocks.push(WorldClock { city: city.into(), zone: zone.into(), utc_offset_mins: 0 });
        }
        s
    }

    /// Old files: clocks that only know an offset get the zone they were meant for.
    fn upgrade(&mut self) {
        for c in &mut self.world_clocks {
            if c.zone.is_empty() {
                let guess = match c.city.as_str() {
                    "Kyiv" | "Kiev" => "Europe/Kyiv",
                    "London" => "Europe/London",
                    "New York" => "America/New_York",
                    "Tokyo" => "Asia/Tokyo",
                    _ => "",
                };
                if zone_exists(guess) {
                    c.zone = guess.into();
                }
            }
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let encoded = toml::to_string_pretty(self).map_err(io::Error::other)?;
        write_private_atomic(path, encoded.as_bytes())
    }

    fn new_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    pub fn add_event(&mut self, mut ev: CalendarEvent) -> String {
        if ev.id.is_empty() || self.events.iter().any(|e| e.id == ev.id) {
            ev.id = self.new_id("ev");
        }
        let id = ev.id.clone();
        self.events.push(ev);
        self.sort();
        id
    }

    /// Replaces the event with the same id.
    pub fn update_event(&mut self, ev: CalendarEvent) -> bool {
        let Some(slot) = self.events.iter_mut().find(|e| e.id == ev.id) else { return false };
        *slot = ev;
        self.sort();
        true
    }

    fn sort(&mut self) {
        self.events.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.start_time.cmp(&b.start_time)));
    }

    pub fn event(&self, id: &str) -> Option<&CalendarEvent> {
        self.events.iter().find(|e| e.id == id)
    }

    pub fn remove_event(&mut self, id: &str) -> Option<CalendarEvent> {
        let i = self.events.iter().position(|e| e.id == id)?;
        Some(self.events.remove(i))
    }

    /// Removes one repeat of a repeating event (its day goes to `exdates`).
    pub fn skip_occurrence(&mut self, id: &str, day: Ymd) -> bool {
        let Some(e) = self.events.iter_mut().find(|e| e.id == id) else { return false };
        let t = day.text();
        if !e.exdates.contains(&t) {
            e.exdates.push(t);
        }
        true
    }

    pub fn add_reminder(&mut self, title: &str, due: &str) -> String {
        let id = self.new_id("rem");
        self.reminders.push(ReminderItem { id: id.clone(), title: title.trim().to_string(), due: due.trim().to_string(), done: false });
        id
    }

    pub fn toggle_reminder(&mut self, id: &str) -> Option<bool> {
        let r = self.reminders.iter_mut().find(|r| r.id == id)?;
        r.done = !r.done;
        Some(r.done)
    }

    pub fn remove_reminder(&mut self, id: &str) -> bool {
        let n = self.reminders.len();
        self.reminders.retain(|r| r.id != id);
        self.reminders.len() != n
    }

    /// Everything that happens between two days of the person's clock (inclusive), in time order.
    pub fn occurrences(&self, from: Ymd, to: Ymd) -> Vec<Occurrence> {
        let mut out = Vec::new();
        for ev in &self.events {
            if ev.problem().is_some() {
                continue;
            }
            expand(ev, from, to, &mut out);
        }
        out.sort_by(|a, b| (a.date, !a.all_day, a.start, &a.title).cmp(&(b.date, !b.all_day, b.start, &b.title)));
        out
    }

    /// What is on one day (all-day events of several days appear on each of their days).
    pub fn on_day(&self, day: Ymd) -> Vec<Occurrence> {
        self.occurrences(day, day)
    }

    /// Reminders that fall in `(after, until]`.
    pub fn alerts(&self, after: i64, until: i64) -> Vec<Alert> {
        let mut out = Vec::new();
        let (first, _) = local_at(after, "");
        let (last, _) = local_at(until, "");
        // A reminder is set at most a week ahead; all-day ones are placed by their own day.
        for o in self.occurrences(first.add_days(-1), last.add_days(8)) {
            let Some(ev) = self.event(&o.event_id) else { continue };
            if !ev.remind {
                continue;
            }
            let at = if o.all_day { instant_at(o.date, 9 * 60, "") - ev.reminder_mins as i64 * 60 } else { o.start - ev.reminder_mins as i64 * 60 };
            if at > after && at <= until {
                let when = if o.all_day { String::new() } else { hm_text(local_at(o.start, "").1) };
                let mut body = when;
                if !o.location.is_empty() {
                    if !body.is_empty() {
                        body.push_str(" · ");
                    }
                    body.push_str(&o.location);
                }
                out.push(Alert { key: format!("{}@{}", o.event_id, o.start), title: o.title.clone(), body, at });
            }
        }
        for r in &self.reminders {
            if r.done {
                continue;
            }
            if let Some(at) = r.due_instant() {
                if at > after && at <= until {
                    out.push(Alert { key: format!("{}@{at}", r.id), title: r.title.clone(), body: String::new(), at });
                }
            }
        }
        out.sort_by_key(|a| a.at);
        out
    }

    /// The first reminder time after `after`, within two days; the daemon sleeps until then.
    pub fn next_alert_after(&self, after: i64) -> Option<i64> {
        self.alerts(after, after + 2 * 86_400).first().map(|a| a.at)
    }
}

/// Days of the rule that fall in `[from_d, to_d]` (days since 1970, in the event's own zone).
fn rule_days(ev: &CalendarEvent, from_d: i64, to_d: i64) -> Vec<i64> {
    let Some(start) = ev.start_day() else { return Vec::new() };
    let start_d = start.days();
    let until_d = Ymd::parse(&ev.until).map(Ymd::days).unwrap_or(i64::MAX);
    let step = ev.interval.max(1) as i64;
    let limit = to_d.min(until_d);
    let counted = ev.count > 0;
    // All candidates from `lo`; with a count they must begin at the start to be counted.
    let mut cand: Vec<i64> = Vec::new();
    let lo = if counted { start_d } else { from_d.max(start_d) };
    match ev.recurrence {
        Recurrence::None => {
            if start_d <= limit {
                cand.push(start_d);
            }
        }
        Recurrence::Daily => {
            let mut d = if lo > start_d { start_d + (lo - start_d + step - 1) / step * step } else { start_d };
            while d <= limit && cand.len() < 200_000 {
                cand.push(d);
                d += step;
            }
        }
        Recurrence::Weekly => {
            let days: Vec<u32> = if ev.by_day.is_empty() { vec![start.weekday()] } else { ev.by_day.iter().map(|d| (*d % 7) as u32).collect() };
            let week0 = start_d - start.weekday() as i64;
            let mut d = lo;
            while d <= limit && cand.len() < 200_000 {
                let wk = (d - week0).div_euclid(7);
                if wk % step == 0 && days.contains(&Ymd::from_days(d).weekday()) {
                    cand.push(d);
                }
                d += 1;
            }
        }
        Recurrence::Monthly | Recurrence::Yearly => {
            let months = if ev.recurrence == Recurrence::Yearly { 12 * step } else { step };
            let base = start.y as i64 * 12 + start.m as i64 - 1;
            let lo_m = { let l = Ymd::from_days(lo); l.y as i64 * 12 + l.m as i64 - 1 };
            let mut k = if lo_m > base { (lo_m - base) / months } else { 0 };
            loop {
                let mi = base + k * months;
                let (y, m) = ((mi.div_euclid(12)) as i32, (mi.rem_euclid(12)) as u32 + 1);
                if (Ymd { y, m, d: 1 }).days() > limit || cand.len() > 200_000 {
                    break;
                }
                // A day that the month does not have (31st, 29 February) is skipped.
                if start.d <= days_in_month(y, m) {
                    cand.push(Ymd { y, m, d: start.d }.days());
                }
                k += 1;
            }
        }
    }
    if counted {
        cand.truncate(ev.count as usize);
    }
    cand.retain(|d| *d >= from_d && *d <= to_d && *d <= until_d && *d >= start_d);
    let ex: Vec<i64> = ev.exdates.iter().filter_map(|e| Ymd::parse(e)).map(Ymd::days).collect();
    cand.retain(|d| !ex.contains(d));
    cand
}

fn expand(ev: &CalendarEvent, from: Ymd, to: Ymd, out: &mut Vec<Occurrence>) {
    let (Some(start), Some(end)) = (ev.start_day(), ev.end_day()) else { return };
    let span = end.days() - start.days();
    // Repeats are looked for on days near the window, in the event's own zone.
    let pad = 2 + span;
    let days = rule_days(ev, from.days() - pad, to.days() + 2);
    let repeats = ev.recurrence != Recurrence::None;
    for d in days {
        let rule_date = Ymd::from_days(d);
        if ev.all_day {
            let last = Ymd::from_days(d + span);
            if last < from || rule_date > to {
                continue;
            }
            out.push(Occurrence {
                event_id: ev.id.clone(),
                title: ev.title.clone(),
                location: ev.location.clone(),
                all_day: true,
                start: instant_at(rule_date, 0, ""),
                end: instant_at(last.add_days(1), 0, ""),
                date: rule_date,
                last_date: last,
                start_min: 0,
                end_min: 0,
                repeats,
                rule_date,
            });
            continue;
        }
        let (s_min, e_min) = (parse_hm(&ev.start_time).unwrap_or(0), parse_hm(&ev.end_time).unwrap_or(0));
        let s = instant_at(rule_date, s_min, &ev.tz);
        let e = instant_at(Ymd::from_days(d + span), e_min, &ev.tz);
        let (date, sm) = local_at(s, "");
        if date < from || date > to {
            continue;
        }
        let (last_date, em) = local_at(e.max(s), "");
        out.push(Occurrence {
            event_id: ev.id.clone(),
            title: ev.title.clone(),
            location: ev.location.clone(),
            all_day: false,
            start: s,
            end: e.max(s),
            date,
            last_date,
            start_min: sm,
            end_min: em,
            repeats,
            rule_date,
        });
    }
}

/// Writes a private file (0600) so that a crash leaves the old one or the new one.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp-{}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), std::process::id()));
    let _ = fs::remove_file(&tmp);
    let r = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(dir).and_then(|d| d.sync_all()).ok();
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

// ---------------------------------------------------------------- iCalendar

fn escape_ics(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            ',' => o.push_str("\\,"),
            ';' => o.push_str("\\;"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            c => o.push(c),
        }
    }
    o
}

fn unescape_ics(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') | Some('N') => o.push('\n'),
                Some(x) => o.push(x),
                None => {}
            }
        } else {
            o.push(c);
        }
    }
    o
}

/// A content line folded at 75 bytes, CRLF-ended, without cutting a character.
fn fold(line: &str, out: &mut String) {
    let mut len = 0usize;
    let mut first = true;
    for c in line.chars() {
        let n = c.len_utf8();
        let limit = if first { 75 } else { 74 };
        if len + n > limit {
            out.push_str("\r\n ");
            len = 0;
            first = false;
        }
        out.push(c);
        len += n;
    }
    out.push_str("\r\n");
}

fn ics_date(d: Ymd) -> String {
    format!("{:04}{:02}{:02}", d.y, d.m, d.d)
}

fn ics_time(d: Ymd, min: u32) -> String {
    format!("{}T{:02}{:02}00", ics_date(d), min / 60, min % 60)
}

const WEEKDAY_CODES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

impl CalendarStore {
    /// All events as an iCalendar file (RFC 5545).
    pub fn export_ics(&self) -> String {
        let mut out = String::new();
        let mut put = |l: String| fold(&l, &mut out);
        put("BEGIN:VCALENDAR".into());
        put("VERSION:2.0".into());
        put("PRODID:-//FavorOS//Calendar//EN".into());
        put("CALSCALE:GREGORIAN".into());
        let stamp = {
            let (d, m) = local_at(now_unix_secs(), "UTC");
            format!("{}Z", ics_time(d, m))
        };
        for ev in &self.events {
            let (Some(start), Some(end)) = (ev.start_day(), ev.end_day()) else { continue };
            put("BEGIN:VEVENT".into());
            put(format!("UID:{}", if ev.uid.is_empty() { format!("{}@favoros", ev.id) } else { ev.uid.clone() }));
            put(format!("DTSTAMP:{stamp}"));
            put(format!("SUMMARY:{}", escape_ics(&ev.title)));
            if ev.all_day {
                put(format!("DTSTART;VALUE=DATE:{}", ics_date(start)));
                put(format!("DTEND;VALUE=DATE:{}", ics_date(end.add_days(1))));
            } else {
                let (s, e) = (parse_hm(&ev.start_time).unwrap_or(0), parse_hm(&ev.end_time).unwrap_or(0));
                if ev.tz == "UTC" {
                    put(format!("DTSTART:{}Z", ics_time(start, s)));
                    put(format!("DTEND:{}Z", ics_time(end, e)));
                } else if ev.tz.is_empty() {
                    put(format!("DTSTART:{}", ics_time(start, s)));
                    put(format!("DTEND:{}", ics_time(end, e)));
                } else {
                    put(format!("DTSTART;TZID={}:{}", ev.tz, ics_time(start, s)));
                    put(format!("DTEND;TZID={}:{}", ev.tz, ics_time(end, e)));
                }
            }
            if !ev.location.is_empty() {
                put(format!("LOCATION:{}", escape_ics(&ev.location)));
            }
            if !ev.notes.is_empty() {
                put(format!("DESCRIPTION:{}", escape_ics(&ev.notes)));
            }
            let freq = match ev.recurrence {
                Recurrence::None => None,
                Recurrence::Daily => Some("DAILY"),
                Recurrence::Weekly => Some("WEEKLY"),
                Recurrence::Monthly => Some("MONTHLY"),
                Recurrence::Yearly => Some("YEARLY"),
            };
            if let Some(f) = freq {
                let mut r = format!("RRULE:FREQ={f}");
                if ev.interval > 1 {
                    r.push_str(&format!(";INTERVAL={}", ev.interval));
                }
                if ev.recurrence == Recurrence::Weekly && !ev.by_day.is_empty() {
                    let days: Vec<&str> = ev.by_day.iter().map(|d| WEEKDAY_CODES[(*d % 7) as usize]).collect();
                    r.push_str(&format!(";BYDAY={}", days.join(",")));
                }
                if ev.count > 0 {
                    r.push_str(&format!(";COUNT={}", ev.count));
                } else if let Some(u) = Ymd::parse(&ev.until) {
                    // The end of the last day, in UTC when the event has a zone.
                    if ev.all_day {
                        r.push_str(&format!(";UNTIL={}", ics_date(u)));
                    } else {
                        let at = instant_at(u, 23 * 60 + 59, &ev.tz);
                        let (d, m) = local_at(at, "UTC");
                        r.push_str(&format!(";UNTIL={}Z", ics_time(d, m)));
                    }
                }
                put(r);
            }
            for x in &ev.exdates {
                if let Some(d) = Ymd::parse(x) {
                    if ev.all_day {
                        put(format!("EXDATE;VALUE=DATE:{}", ics_date(d)));
                    } else {
                        let s = parse_hm(&ev.start_time).unwrap_or(0);
                        let tzp = if ev.tz.is_empty() || ev.tz == "UTC" { String::new() } else { format!(";TZID={}", ev.tz) };
                        put(format!("EXDATE{tzp}:{}{}", ics_time(d, s), if ev.tz == "UTC" { "Z" } else { "" }));
                    }
                }
            }
            if ev.remind {
                put("BEGIN:VALARM".into());
                put("ACTION:DISPLAY".into());
                put(format!("DESCRIPTION:{}", escape_ics(&ev.title)));
                put(format!("TRIGGER:-PT{}M", ev.reminder_mins));
                put("END:VALARM".into());
            }
            put("END:VEVENT".into());
        }
        put("END:VCALENDAR".into());
        out
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub added: usize,
    /// Events that were already here (same UID) and were replaced.
    pub updated: usize,
    /// Cancelled events and ones without a usable date.
    pub skipped: usize,
    /// Repeat rules or zones this program does not understand: the event came in simpler.
    pub simplified: usize,
}

/// Content lines of a file: unfolded, whatever the line ends.
fn unfold(ics: &str) -> Vec<String> {
    let text = ics.strip_prefix('\u{feff}').unwrap_or(ics);
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&line[1..]);
        } else {
            lines.push(line.to_string());
        }
    }
    lines
}

/// `NAME;PARAM=x:value` → (NAME, params, value).
fn split_prop(line: &str) -> Option<(String, HashMap<String, String>, &str)> {
    // The first colon outside quotes ends the name and parameters.
    let mut in_q = false;
    let mut at = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_q = !in_q,
            ':' if !in_q => {
                at = Some(i);
                break;
            }
            _ => {}
        }
    }
    let at = at?;
    let (head, value) = (&line[..at], &line[at + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    Some((name, params, value))
}

/// Windows zone names that other programs write, to IANA.
fn windows_zone(name: &str) -> Option<&'static str> {
    Some(match name {
        "W. Europe Standard Time" => "Europe/Berlin",
        "Central Europe Standard Time" => "Europe/Budapest",
        "Romance Standard Time" => "Europe/Paris",
        "GMT Standard Time" => "Europe/London",
        "FLE Standard Time" => "Europe/Kyiv",
        "E. Europe Standard Time" => "Europe/Chisinau",
        "Russian Standard Time" => "Europe/Moscow",
        "Eastern Standard Time" => "America/New_York",
        "Central Standard Time" => "America/Chicago",
        "Mountain Standard Time" => "America/Denver",
        "Pacific Standard Time" => "America/Los_Angeles",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "China Standard Time" => "Asia/Shanghai",
        "India Standard Time" => "Asia/Kolkata",
        "UTC" => "UTC",
        _ => return None,
    })
}

struct IcsTime {
    date: Ymd,
    /// None for a date without a time.
    minutes: Option<u32>,
    utc: bool,
}

fn parse_ics_time(value: &str) -> Option<IcsTime> {
    let v = value.trim();
    let (d, t) = match v.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (v, None),
    };
    if d.len() != 8 || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date = Ymd::parse(&format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8]))?;
    let Some(t) = t else { return Some(IcsTime { date, minutes: None, utc: false }) };
    let utc = t.ends_with('Z') || t.ends_with('z');
    let t = t.trim_end_matches(['Z', 'z']);
    if t.len() < 4 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u32, u32) = (t[0..2].parse().ok()?, t[2..4].parse().ok()?);
    (h < 24 && m < 60).then_some(IcsTime { date, minutes: Some(h * 60 + m), utc })
}

/// `PT15M`, `-PT1H30M`, `P1D`, `P1W` in minutes (sign kept).
fn parse_duration_min(v: &str) -> Option<i64> {
    let v = v.trim();
    let (neg, v) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    let v = v.strip_prefix('P')?;
    let (mut total, mut num, mut in_time) = (0i64, String::new(), false);
    for c in v.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                total += match c {
                    'W' => n * 7 * 1440,
                    'D' => n * 1440,
                    'H' => n * 60,
                    'M' if in_time => n,
                    'S' => n / 60,
                    _ => return None,
                };
            }
            _ => return None,
        }
    }
    Some(if neg { -total } else { total })
}

impl CalendarStore {
    /// Brings the events of an iCalendar file in. Tolerant of other programs' files: any line end,
    /// folded lines, parameters, UTC and zone times, all-day events, DURATION, alarms. An event with
    /// a UID that is already here replaces it.
    pub fn import_ics(&mut self, ics: &str) -> ImportReport {
        let mut rep = ImportReport::default();
        let lines = unfold(ics);
        let mut i = 0;
        let mut found: Vec<(CalendarEvent, Option<Ymd>, bool)> = Vec::new();
        while i < lines.len() {
            if lines[i].trim().eq_ignore_ascii_case("BEGIN:VEVENT") {
                let mut j = i + 1;
                // Nested components (VALARM) are read inside the event.
                while j < lines.len() && !lines[j].trim().eq_ignore_ascii_case("END:VEVENT") {
                    j += 1;
                }
                match parse_vevent(&lines[i + 1..j.min(lines.len())], &mut rep) {
                    Some(x) => found.push(x),
                    None => rep.skipped += 1,
                }
                i = j;
            }
            i += 1;
        }
        // A changed single occurrence (RECURRENCE-ID) replaces that day of the repeating event.
        let masters: Vec<String> = found.iter().filter(|(_, rid, _)| rid.is_none()).map(|(e, _, _)| e.uid.clone()).collect();
        for (mut ev, rid, _) in found {
            if let Some(day) = rid {
                if let Some(m) = self.events.iter_mut().find(|m| !ev.uid.is_empty() && m.uid == ev.uid && m.recurrence != Recurrence::None) {
                    let t = day.text();
                    if !m.exdates.contains(&t) {
                        m.exdates.push(t);
                    }
                }
                ev.uid = String::new();
                self.add_event(ev);
                rep.added += 1;
                continue;
            }
            let _ = &masters;
            if !ev.uid.is_empty() {
                if let Some(old) = self.events.iter().position(|e| e.uid == ev.uid) {
                    ev.id = self.events[old].id.clone();
                    self.events[old] = ev;
                    self.sort();
                    rep.updated += 1;
                    continue;
                }
            }
            self.add_event(ev);
            rep.added += 1;
        }
        rep
    }
}

fn parse_vevent(lines: &[String], rep: &mut ImportReport) -> Option<(CalendarEvent, Option<Ymd>, bool)> {
    let mut ev = CalendarEvent { remind: false, reminder_mins: 15, ..Default::default() };
    let (mut dtstart, mut dtend, mut duration) = (None::<(IcsTime, String)>, None::<(IcsTime, String)>, None::<i64>);
    let mut rid = None;
    let mut in_alarm = false;
    let mut alarm_min: Option<u32> = None;
    let mut simplified = false;
    for line in lines {
        let t = line.trim();
        if t.eq_ignore_ascii_case("BEGIN:VALARM") {
            in_alarm = true;
            continue;
        }
        if t.eq_ignore_ascii_case("END:VALARM") {
            in_alarm = false;
            continue;
        }
        let Some((name, params, value)) = split_prop(t) else { continue };
        if in_alarm {
            if name == "TRIGGER" && alarm_min.is_none() {
                if let Some(m) = parse_duration_min(value) {
                    // "At the start" and "before"; a trigger after the start is not a reminder.
                    if m <= 0 && params.get("RELATED").map(|r| r != "END").unwrap_or(true) {
                        alarm_min = Some((-m) as u32);
                    }
                }
            }
            continue;
        }
        let zone_of = |p: &HashMap<String, String>, simplified: &mut bool| -> String {
            match p.get("TZID") {
                None => String::new(),
                Some(z) if zone_exists(z) => z.clone(),
                Some(z) => match windows_zone(z) {
                    Some(w) => w.to_string(),
                    None => {
                        *simplified = true;
                        String::new()
                    }
                },
            }
        };
        match name.as_str() {
            "UID" => ev.uid = value.trim().to_string(),
            "SUMMARY" => ev.title = unescape_ics(value).trim().to_string(),
            "LOCATION" => ev.location = unescape_ics(value).trim().to_string(),
            "DESCRIPTION" => ev.notes = unescape_ics(value),
            "STATUS" if value.trim().eq_ignore_ascii_case("CANCELLED") => return None,
            "DTSTART" => dtstart = parse_ics_time(value).map(|t| (t, zone_of(&params, &mut simplified))),
            "DTEND" => dtend = parse_ics_time(value).map(|t| (t, zone_of(&params, &mut simplified))),
            "DURATION" => duration = parse_duration_min(value),
            "RECURRENCE-ID" => rid = parse_ics_time(value).map(|t| t.date),
            "RRULE" => {
                for part in value.split(';') {
                    let Some((k, v)) = part.split_once('=') else { continue };
                    match k.to_ascii_uppercase().as_str() {
                        "FREQ" => {
                            ev.recurrence = match v.to_ascii_uppercase().as_str() {
                                "DAILY" => Recurrence::Daily,
                                "WEEKLY" => Recurrence::Weekly,
                                "MONTHLY" => Recurrence::Monthly,
                                "YEARLY" => Recurrence::Yearly,
                                _ => {
                                    simplified = true;
                                    Recurrence::None
                                }
                            }
                        }
                        "INTERVAL" => ev.interval = v.parse().unwrap_or(1).max(1),
                        "COUNT" => ev.count = v.parse().unwrap_or(0),
                        "UNTIL" => {
                            if let Some(u) = parse_ics_time(v) {
                                ev.until = u.date.text();
                            }
                        }
                        "BYDAY" => {
                            for code in v.split(',') {
                                // "2MO" (the second Monday) is a rule this program does not have.
                                match WEEKDAY_CODES.iter().position(|c| code.eq_ignore_ascii_case(c)) {
                                    Some(p) => ev.by_day.push(p as u8),
                                    None => simplified = true,
                                }
                            }
                        }
                        "WKST" => {}
                        _ => simplified = true,
                    }
                }
            }
            "EXDATE" => {
                for v in value.split(',') {
                    if let Some(t) = parse_ics_time(v) {
                        // Kept in the zone of the event's start; a UTC value is shifted when known below.
                        ev.exdates.push(t.date.text());
                    }
                }
            }
            _ => {}
        }
    }
    if ev.recurrence != Recurrence::Weekly {
        ev.by_day.clear();
    }
    let (start, tz) = dtstart?;
    if ev.title.is_empty() {
        ev.title = "(no title)".into();
    }
    ev.date = start.date.text();
    match start.minutes {
        None => {
            ev.all_day = true;
            let end = match dtend {
                // The end day of an all-day event is the day after its last one.
                Some((e, _)) => e.date.add_days(-1).max(start.date),
                None => match duration {
                    Some(m) if m >= 1440 => start.date.add_days(m / 1440 - 1),
                    _ => start.date,
                },
            };
            ev.end_date = if end > start.date { end.text() } else { String::new() };
        }
        Some(s) => {
            ev.tz = if start.utc { "UTC".into() } else { tz };
            ev.start_time = hm_text(s);
            let (end_date, end_min) = match (dtend, duration) {
                (Some((e, _)), _) => match e.minutes {
                    Some(m) => (e.date, m),
                    None => (e.date, s),
                },
                (None, Some(m)) if m >= 0 => {
                    let total = s as i64 + m;
                    (start.date.add_days(total.div_euclid(1440)), total.rem_euclid(1440) as u32)
                }
                _ => (start.date, s),
            };
            ev.end_time = hm_text(end_min);
            ev.end_date = if end_date > start.date { end_date.text() } else { String::new() };
            if end_date == start.date && end_min < s {
                ev.end_time = hm_text(s);
            }
        }
    }
    if let Some(m) = alarm_min {
        ev.remind = true;
        ev.reminder_mins = m.min(7 * 1440);
    }
    if ev.problem().is_some() {
        return None;
    }
    if simplified {
        rep.simplified += 1;
    }
    Some((ev, rid, simplified))
}

#[cfg(test)]
mod tests {
    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());
    /// Tests that change the viewer's zone run one at a time and put it back.
    pub(crate) struct Viewer(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    pub(crate) fn viewer(z: &str) -> Viewer {
        let g = Viewer(SERIAL.lock().unwrap_or_else(|e| e.into_inner()));
        set_viewer_zone(z);
        g
    }
    impl Drop for Viewer {
        fn drop(&mut self) {
            }
    }

    fn d(y: i32, m: u32, day: u32) -> Ymd {
        Ymd { y, m, d: day }
    }

    fn ev(title: &str, date: &str) -> CalendarEvent {
        CalendarEvent { title: title.into(), date: date.into(), ..Default::default() }
    }

    #[test]
    fn date_arithmetic_matches_the_calendar() {
        assert_eq!(d(1970, 1, 1).days(), 0);
        assert_eq!(Ymd::from_days(d(2026, 12, 23).days()), d(2026, 12, 23));
        assert_eq!(d(2026, 12, 23).weekday(), 2, "Wednesday");
        assert_eq!(d(2024, 2, 29).add_days(1), d(2024, 3, 1));
        assert!(Ymd::parse("2025-02-29").is_none() && Ymd::parse("2024-02-29").is_some());
        assert!(Ymd::parse("2024-13-01").is_none() && Ymd::parse("garbage").is_none());
        assert_eq!(parse_hm("9:05"), Some(545));
        assert!(parse_hm("24:00").is_none() && parse_hm("12:60").is_none() && parse_hm("123:00").is_none());
    }

    #[test]
    fn daylight_saving_moves_the_instant_not_the_wall_clock() {
        if !zone_exists("Europe/Berlin") {
            return;
        }
        // 09:00 Berlin: UTC+1 in winter, UTC+2 in summer.
        let winter = instant_at(d(2026, 1, 15), 9 * 60, "Europe/Berlin");
        let summer = instant_at(d(2026, 7, 15), 9 * 60, "Europe/Berlin");
        assert_eq!(local_at(winter, "UTC").1, 8 * 60);
        assert_eq!(local_at(summer, "UTC").1, 7 * 60);
        assert_eq!(offset_minutes(summer, "Europe/Berlin"), 120);
        assert_eq!(offset_minutes(winter, "Europe/Berlin"), 60);
        // The skipped hour (2026-03-29 02:30 does not exist in Berlin) lands after it.
        let gap = instant_at(d(2026, 3, 29), 2 * 60 + 30, "Europe/Berlin");
        assert!(local_at(gap, "Europe/Berlin").1 >= 3 * 60);
    }

    #[test]
    fn a_weekly_meeting_in_another_zone_keeps_its_hour_across_dst() {
        if !zone_exists("America/New_York") {
            return;
        }
        let _v = viewer("UTC");
        let mut s = CalendarStore::default();
        let mut e = ev("Standup", "2026-03-02"); // a Monday
        e.recurrence = Recurrence::Weekly;
        e.tz = "America/New_York".into();
        e.start_time = "09:00".into();
        e.end_time = "09:30".into();
        s.add_event(e);
        let occ = s.occurrences(d(2026, 3, 1), d(2026, 3, 31));
        assert_eq!(occ.len(), 5);
        // before 8 March: UTC-5 (14:00 UTC); after: UTC-4 (13:00 UTC)
        assert_eq!(occ[0].start_min, 14 * 60);
        assert_eq!(occ[2].start_min, 13 * 60);
    }

    #[test]
    fn repeats_follow_interval_until_count_and_exceptions() {
        let _v = viewer("UTC");
        let mut s = CalendarStore::default();
        let mut a = ev("Every other day", "2026-01-01");
        a.recurrence = Recurrence::Daily;
        a.interval = 2;
        a.until = "2026-01-09".into();
        let mut b = ev("Mon and Thu", "2026-01-05");
        b.recurrence = Recurrence::Weekly;
        b.by_day = vec![0, 3];
        b.count = 5;
        let mut c = ev("Monthly 31st", "2026-01-31");
        c.recurrence = Recurrence::Monthly;
        let mut y = ev("Leap day", "2024-02-29");
        y.recurrence = Recurrence::Yearly;
        let mut x = ev("Skipped", "2026-01-12");
        x.recurrence = Recurrence::Weekly;
        x.exdates = vec!["2026-01-19".into()];
        for e in [a, b, c, y, x] {
            s.add_event(e);
        }
        let in_jan = s.occurrences(d(2026, 1, 1), d(2026, 1, 31));
        let titles = |t: &str| in_jan.iter().filter(|o| o.title == t).map(|o| o.date.d).collect::<Vec<_>>();
        assert_eq!(titles("Every other day"), vec![1, 3, 5, 7, 9]);
        assert_eq!(titles("Mon and Thu"), vec![5, 8, 12, 15, 19]);
        assert_eq!(titles("Monthly 31st"), vec![31]);
        assert_eq!(titles("Skipped"), vec![12, 26]);
        let feb = s.occurrences(d(2026, 2, 1), d(2026, 3, 31));
        assert_eq!(feb.iter().filter(|o| o.title == "Monthly 31st").map(|o| (o.date.m, o.date.d)).collect::<Vec<_>>(), vec![(3, 31)], "no 31 February or April");
        let leap = s.occurrences(d(2028, 1, 1), d(2029, 12, 31));
        assert_eq!(leap.iter().filter(|o| o.title == "Leap day").count(), 1, "only 2028");
        // far from the start stays quick and right
        let far = s.occurrences(d(2090, 1, 1), d(2090, 1, 7));
        assert!(far.iter().any(|o| o.title == "Skipped"));
    }

    #[test]
    fn all_day_events_span_their_days_and_ignore_zones() {
        let _v = viewer("Asia/Tokyo");
        let mut s = CalendarStore::default();
        let mut e = ev("Trip", "2026-06-10");
        e.all_day = true;
        e.end_date = "2026-06-12".into();
        s.add_event(e);
        for day in [10, 11, 12] {
            assert_eq!(s.on_day(d(2026, 6, day)).len(), 1, "day {day}");
        }
        assert!(s.on_day(d(2026, 6, 9)).is_empty() && s.on_day(d(2026, 6, 13)).is_empty());
    }

    #[test]
    fn reminders_ring_once_at_the_right_time() {
        let _v = viewer("UTC");
        let mut s = CalendarStore::default();
        let mut e = ev("Dentist", "2026-05-04");
        e.start_time = "10:00".into();
        e.end_time = "11:00".into();
        e.reminder_mins = 30;
        e.location = "Main street".into();
        s.add_event(e);
        let ten = instant_at(d(2026, 5, 4), 600, "");
        let a = s.alerts(ten - 3600, ten);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].at, ten - 1800);
        assert_eq!(a[0].body, "10:00 · Main street");
        assert!(s.alerts(ten - 1800, ten).is_empty(), "already rung");
        assert_eq!(s.next_alert_after(ten - 7200), Some(ten - 1800));
        // a reminder of the list, and one in free text from an old file that cannot ring
        let id = s.add_reminder("Call mum", "2026-05-04 18:00");
        s.add_reminder("Someday", "Today evening");
        let six = instant_at(d(2026, 5, 4), 18 * 60, "");
        let a = s.alerts(six - 60, six);
        assert_eq!(a.len(), 1);
        s.toggle_reminder(&id);
        assert!(s.alerts(six - 60, six).is_empty(), "done ones stay quiet");
    }

    #[test]
    fn events_with_problems_are_named() {
        assert_eq!(ev("", "2026-01-01").problem(), Some("title"));
        assert_eq!(ev("x", "31.12.2026").problem(), Some("date"));
        let mut e = ev("x", "2026-01-01");
        e.start_time = "25:00".into();
        assert_eq!(e.problem(), Some("time"));
        let mut e = ev("x", "2026-01-01");
        e.end_time = "08:00".into();
        assert_eq!(e.problem(), Some("end"));
        let mut e = ev("x", "2026-01-01");
        e.tz = "Mars/Olympus".into();
        assert_eq!(e.problem(), Some("zone"));
        assert_eq!(ev("x", "2026-01-01").problem(), None);
    }

    #[test]
    fn ics_round_trip_keeps_everything_that_matters() {
        let mut s = CalendarStore::default();
        let mut e = ev("Review, with; special \\ chars\nand a new line", "2026-12-24");
        e.start_time = "14:30".into();
        e.end_time = "15:15".into();
        e.location = "Main Studio".into();
        e.recurrence = Recurrence::Weekly;
        e.by_day = vec![0, 2];
        e.interval = 2;
        e.until = "2027-03-01".into();
        e.exdates = vec!["2026-12-28".into()];
        e.tz = "Europe/Berlin".into();
        e.notes = "bring the laptop".into();
        e.reminder_mins = 10;
        let mut t = ev("Holiday", "2026-12-25");
        t.all_day = true;
        t.end_date = "2026-12-27".into();
        t.remind = false;
        s.add_event(e.clone());
        s.add_event(t);
        let ics = s.export_ics();
        assert!(ics.contains("\r\n") && ics.contains("DTEND;VALUE=DATE:20261228"));
        assert!(ics.lines().all(|l| l.len() <= 76), "folded");
        let mut back = CalendarStore::default();
        let rep = back.import_ics(&ics);
        assert_eq!((rep.added, rep.updated, rep.skipped, rep.simplified), (2, 0, 0, 0));
        let r = back.events.iter().find(|x| x.title.starts_with("Review")).unwrap();
        assert_eq!(r.title, e.title);
        assert_eq!((r.date.as_str(), r.start_time.as_str(), r.end_time.as_str()), ("2026-12-24", "14:30", "15:15"));
        assert_eq!((r.recurrence, r.by_day.clone(), r.interval, r.until.as_str()), (Recurrence::Weekly, vec![0, 2], 2, "2027-03-01"));
        assert_eq!((r.tz.as_str(), r.reminder_mins, r.remind, r.notes.as_str()), ("Europe/Berlin", 10, true, "bring the laptop"));
        assert_eq!(r.exdates, vec!["2026-12-28"]);
        let h = back.events.iter().find(|x| x.title == "Holiday").unwrap();
        assert!(h.all_day && h.end_date == "2026-12-27" && !h.remind);
        // again: the same UIDs replace, nothing doubles
        let rep = back.import_ics(&ics);
        assert_eq!((rep.added, rep.updated), (0, 2));
        assert_eq!(back.events.len(), 2);
    }

    #[test]
    fn ics_from_other_programs_is_read() {
        let outlook = "\u{feff}BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:abc\nDTSTART;TZID=W. Europe Standard Time:20260105T090000\nDURATION:PT1H30M\nSUMMARY:Long\n title folded\nRRULE:FREQ=MONTHLY;BYDAY=2MO\nBEGIN:VALARM\nTRIGGER:-PT1H\nACTION:DISPLAY\nEND:VALARM\nEND:VEVENT\nBEGIN:VEVENT\nUID:g1\nDTSTART:20260106T180000Z\nDTEND:20260106T190000Z\nSUMMARY:Google call\nSTATUS:CANCELLED\nEND:VEVENT\nBEGIN:VEVENT\nUID:g2\nDTSTART;VALUE=DATE:20260301\nSUMMARY:Birthday\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:No date at all\nEND:VEVENT\nBEGIN:VEVENT\nUID:z\nDTSTART;TZID=Mars/Base:20260105T090000\nSUMMARY:Odd zone\nEND:VEVENT\nEND:VCALENDAR\n";
        let mut s = CalendarStore::default();
        let rep = s.import_ics(outlook);
        assert_eq!((rep.added, rep.skipped), (3, 2));
        assert_eq!(rep.simplified, 2, "the 2nd Monday rule and the unknown zone");
        let o = s.events.iter().find(|e| e.uid == "abc").unwrap();
        assert_eq!((o.title.as_str(), o.end_time.as_str(), o.reminder_mins, o.remind), ("Longtitle folded", "10:30", 60, true));
        assert_eq!(o.tz, "Europe/Berlin");
        let b = s.events.iter().find(|e| e.uid == "g2").unwrap();
        assert!(b.all_day && b.end_date.is_empty());
        // garbage in, nothing out
        let mut t = CalendarStore::default();
        assert_eq!(t.import_ics("this is not a calendar \u{0}\u{1}"), ImportReport::default());
        assert_eq!(t.import_ics("BEGIN:VEVENT\nDTSTART:2026\nEND:VEVENT").skipped, 1);
    }

    #[test]
    fn changed_single_occurrences_replace_that_day() {
        let ics = "BEGIN:VEVENT\nUID:m\nDTSTART:20260105T090000\nDTEND:20260105T100000\nSUMMARY:Weekly\nRRULE:FREQ=WEEKLY\nEND:VEVENT\nBEGIN:VEVENT\nUID:m\nRECURRENCE-ID:20260112T090000\nDTSTART:20260112T150000\nDTEND:20260112T160000\nSUMMARY:Weekly (moved)\nEND:VEVENT\n";
        let _v = viewer("UTC");
        let mut s = CalendarStore::default();
        s.import_ics(ics);
        let occ = s.occurrences(d(2026, 1, 5), d(2026, 1, 19));
        let weekly: Vec<_> = occ.iter().filter(|o| o.title == "Weekly").map(|o| o.date.d).collect();
        assert_eq!(weekly, vec![5, 19], "the 12th is not repeated");
        assert!(occ.iter().any(|o| o.title == "Weekly (moved)" && o.date.d == 12 && o.start_min == 15 * 60));
    }

    #[test]
    fn old_files_stay_readable_and_a_broken_file_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("calendar.toml");
        fs::write(
            &old,
            "next_id = 3\n[[events]]\nid = \"ev-1\"\ntitle = \"Standup\"\ndate = \"2026-12-24\"\nstart_time = \"09:00\"\nend_time = \"10:00\"\nlocation = \"\"\nrecurrence = \"weekly\"\nreminder_mins = 15\nnotify_phone = true\n[[reminders]]\nid = \"rem-2\"\ntitle = \"Buy hub\"\ndue = \"Today 18:00\"\ndone = false\nnotify_phone = true\n[[world_clocks]]\ncity = \"Kyiv\"\nutc_offset_mins = 120\n",
        )
        .unwrap();
        let new = dir.path().join("data").join("calendar.toml");
        let s = CalendarStore::load(&new, Some(&old)).unwrap();
        assert_eq!((s.events.len(), s.reminders.len(), s.next_id), (1, 1, 3));
        assert!(s.events[0].remind && s.events[0].interval == 1 && s.events[0].recurrence == Recurrence::Weekly);
        assert!(s.reminders[0].due_instant().is_none());
        s.save(&new).unwrap();
        assert!(old.exists());
        assert_eq!(CalendarStore::load(&new, Some(&old)).unwrap().events.len(), 1);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&new).unwrap().permissions().mode() & 0o777, 0o600);
        fs::write(&new, "events = [ this is broken").unwrap();
        assert!(CalendarStore::load(&new, Some(&old)).is_err());
    }

    #[test]
    fn world_clock_shows_the_zone_with_its_daylight_saving() {
        if !zone_exists("Europe/Kyiv") {
            return;
        }
        let c = WorldClock { city: "Kyiv".into(), zone: "Europe/Kyiv".into(), utc_offset_mins: 0 };
        let winter = instant_at(d(2026, 1, 15), 12 * 60, "UTC");
        let summer = instant_at(d(2026, 7, 15), 12 * 60, "UTC");
        assert_eq!(c.now(winter), (14 * 60, 120));
        assert_eq!(c.now(summer), (15 * 60, 180));
        let fixed = WorldClock { city: "X".into(), zone: String::new(), utc_offset_mins: -300 };
        assert_eq!(fixed.now(winter), (7 * 60, -300));
    }
}

/// Reminders that were not rung yet at `now`: the ones after `last_checked`, but none older than
/// six hours (a computer that was off for days does not shout about last week).
pub const MAX_LATE_SECS: i64 = 6 * 3600;

pub fn due_now(store: &CalendarStore, last_checked: i64, now: i64) -> Vec<Alert> {
    store.alerts(last_checked.max(now - MAX_LATE_SECS), now)
}

#[cfg(test)]
mod due_tests {
    use super::*;
    use crate::tests::viewer;

    #[test]
    fn a_long_sleep_does_not_replay_old_reminders() {
        let _v = viewer("UTC");
        let mut s = CalendarStore::default();
        s.add_reminder("old", "2020-01-01 10:00");
        let at = s.reminders[0].due_instant().unwrap();
        assert!(due_now(&s, at - 60, at + 30).len() == 1);
        assert!(due_now(&s, at - 60, at + MAX_LATE_SECS + 30).is_empty());
    }
}
