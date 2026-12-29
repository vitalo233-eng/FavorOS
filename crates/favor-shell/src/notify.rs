//! Notification protocol parsing (`favor-notifyd` line/JSON protocol), banner display queue,
//! and notification history store.

use favor_config::note_log::{self, LoggedNote, NoteLog};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;

/// Default auto-dismiss timeout when `timeout_ms < 0`.
pub const DEFAULT_BANNER_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for local system error banners (e.g. failed Wi-Fi/BT/rfkill toggle).
pub const ERROR_BANNER_TIMEOUT: Duration = Duration::from_secs(4);
/// Maximum number of banners shown simultaneously at top-right.
pub const MAX_VISIBLE_BANNERS: usize = 3;
/// Maximum number of notifications retained in calendar popover history.
pub const MAX_HISTORY: usize = 50;

/// One notification parsed from `favor-notifyd` JSON or created locally for shell errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyNote {
    pub id: u32,
    pub app: String,
    pub icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    /// 0 = low, 1 = normal, 2 = critical (never auto-expires).
    pub urgency: u8,
    /// -1 = default (5 s), 0 = never expire, > 0 = explicit milliseconds.
    pub timeout_ms: i32,
    /// Unix timestamp in seconds.
    pub time: u64,
    /// System sound: "" (default), "none", "event:<theme name>", "file:<path>".
    pub sound: String,
    /// The note's own picture (a face, an album cover), a file.
    pub image: String,
    /// The program's desktop id, when it told it.
    pub desktop: String,
    /// Progress in percent, -1 = none.
    pub value: i32,
    /// Only a banner: not kept in the list.
    pub transient: bool,
    /// Stays after one of its actions was used.
    pub resident: bool,
    /// What the empty field of an answer says (`inline-reply`).
    pub reply_hint: String,
}

impl Default for NotifyNote {
    fn default() -> Self {
        Self {
            id: 0,
            app: String::new(),
            icon: String::new(),
            summary: String::new(),
            body: String::new(),
            actions: Vec::new(),
            urgency: 1,
            timeout_ms: -1,
            time: 0,
            sound: String::new(),
            image: String::new(),
            desktop: String::new(),
            value: -1,
            transient: false,
            resident: false,
            reply_hint: String::new(),
        }
    }
}

impl NotifyNote {
    /// Whether the note came from the program with this desktop id, name and window name.
    pub fn is_from(&self, id: &str, name: &str, window: &str) -> bool {
        note_is_from(&self.desktop, &self.app, id, name, window)
    }
}

/// [`NotifyNote::is_from`] for what a note tells of its program: `desktop` id and `app` name.
pub fn note_is_from(desktop: &str, app: &str, id: &str, name: &str, window: &str) -> bool {
    let bare = |s: &str| s.trim_end_matches(".desktop").to_lowercase();
    let same = |a: &str, b: &str| !a.is_empty() && bare(a) == bare(b);
    if !desktop.is_empty() {
        return same(desktop, id) || same(desktop, window);
    }
    same(app, name) || same(app, id) || same(app, window)
}

/// A program that keeps the screen on, or only the computer awake.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct AwakeHold {
    pub app: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub sleep_only: bool,
}

/// One line received from `favor-notifyd` over `$XDG_RUNTIME_DIR/favor-notify.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyServerLine {
    Show(NotifyNote),
    Item(NotifyNote),
    Close(u32),
    /// The note was used, its program is gone: it has to be started.
    Open(NotifyNote),
    Dnd(bool),
    /// Programs that keep the screen on, all of them.
    Awake(Vec<AwakeHold>),
    /// A program asks to lock the screen.
    Lock,
    /// A program says the person is there (a game, a presentation).
    Activity,
    End,
    Ok,
    Error(String),
}

/// Parses a single line from `favor-notifyd` (`show <json>`, `item <json>`, `close <id>`,
/// `dnd <0|1>`, `end`, `ok`, `error <msg>`).
pub fn parse_server_line(line: &str) -> Result<NotifyServerLine, String> {
    let trimmed = line.trim();
    if trimmed == "end" {
        return Ok(NotifyServerLine::End);
    }
    if trimmed == "ok" {
        return Ok(NotifyServerLine::Ok);
    }
    if trimmed == "lock" {
        return Ok(NotifyServerLine::Lock);
    }
    if trimmed == "activity" {
        return Ok(NotifyServerLine::Activity);
    }
    if let Some(rest) = trimmed.strip_prefix("awake ") {
        return serde_json::from_str(rest).map(NotifyServerLine::Awake).map_err(|e| format!("awake: {e}"));
    }
    if let Some(rest) = trimmed.strip_prefix("show ") {
        return Ok(NotifyServerLine::Show(parse_note_json(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("open ") {
        return Ok(NotifyServerLine::Open(parse_note_json(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("item ") {
        return Ok(NotifyServerLine::Item(parse_note_json(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("close ") {
        let id = rest
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("invalid close id: {rest}"))?;
        return Ok(NotifyServerLine::Close(id));
    }
    if let Some(rest) = trimmed.strip_prefix("dnd ") {
        let val = match rest.trim() {
            "1" | "on" | "true" => true,
            "0" | "off" | "false" => false,
            other => return Err(format!("invalid dnd value: {other}")),
        };
        return Ok(NotifyServerLine::Dnd(val));
    }
    if let Some(rest) = trimmed.strip_prefix("error ") {
        return Ok(NotifyServerLine::Error(rest.trim().to_string()));
    }
    Err(format!("unknown notifyd line: {trimmed}"))
}

/// Parses a JSON object emitted by `favor-notifyd` (`Note::json`).
pub fn parse_note_json(raw: &str) -> Result<NotifyNote, String> {
    let mut p = JsonParser::new(raw);
    p.skip_ws();
    p.expect_byte(b'{')?;

    let mut id: Option<u32> = None;
    let mut app = String::new();
    let mut icon = String::new();
    let mut summary = String::new();
    let mut body = String::new();
    let mut actions: Vec<(String, String)> = Vec::new();
    let mut urgency: u8 = 1;
    let mut timeout_ms: i32 = -1;
    let mut time: u64 = 0;
    let mut sound = String::new();
    let mut more = NotifyNote::default();

    p.skip_ws();
    if p.peek() == Some(b'}') {
        let _ = p.pos;
    } else {
        loop {
            p.skip_ws();
            let key = p.parse_string()?;
            p.skip_ws();
            p.expect_byte(b':')?;
            p.skip_ws();
            match key.as_str() {
                "id" => {
                    let v = p.parse_i64()?;
                    if v < 0 || v > i64::from(u32::MAX) {
                        return Err(format!("notification id out of range: {v}"));
                    }
                    id = Some(v as u32);
                }
                "app" => app = p.parse_string()?,
                "icon" => icon = p.parse_string()?,
                "summary" => summary = p.parse_string()?,
                "body" => body = p.parse_string()?,
                "actions" => actions = p.parse_actions()?,
                "urgency" => {
                    let v = p.parse_i64()?;
                    urgency = v.clamp(0, 2) as u8;
                }
                "timeout_ms" => {
                    let v = p.parse_i64()?;
                    timeout_ms = v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                }
                "time" => {
                    let v = p.parse_i64()?;
                    time = v.max(0) as u64;
                }
                "sound" => sound = p.parse_string()?,
                "image" => more.image = p.parse_string()?,
                "desktop" => more.desktop = p.parse_string()?,
                "value" => more.value = p.parse_i64()?.clamp(-1, 100) as i32,
                "transient" => more.transient = p.parse_i64()? != 0,
                "resident" => more.resident = p.parse_i64()? != 0,
                "reply_hint" => more.reply_hint = p.parse_string()?,
                _ => p.skip_value()?,
            }
            p.skip_ws();
            match p.peek() {
                Some(b',') => p.pos += 1,
                Some(b'}') => {
                    break;
                }
                other => {
                    return Err(format!(
                        "expected ',' or '}}' at byte {}, found {:?}",
                        p.pos,
                        other.map(|b| b as char)
                    ));
                }
            }
        }
    }

    let id = id.ok_or_else(|| "missing required 'id' field in notification JSON".to_string())?;
    Ok(NotifyNote {
        id,
        app,
        icon,
        summary,
        body,
        actions,
        urgency,
        timeout_ms,
        time,
        sound,
        ..more
    })
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!(
                "expected '{}' at byte {}, found {:?}",
                expected as char,
                self.pos,
                other.map(|b| b as char)
            )),
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "unterminated escape in JSON string".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate: consume trailing \uXXXX low surrogate if present.
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + ((u32::from(code) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    if let Some(ch) = char::from_u32(combined) {
                                        out.push(ch);
                                        continue;
                                    }
                                }
                            }
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else if let Some(ch) = char::from_u32(u32::from(code)) {
                            out.push(ch);
                        } else {
                            out.push(char::REPLACEMENT_CHARACTER);
                        }
                    }
                    other => return Err(format!("invalid JSON escape '\\{}'", other as char)),
                }
            } else {
                // Copy a full UTF-8 character safely from the underlying &str slice.
                let rest = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| "unexpected EOF in JSON string".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\uXXXX escape".to_string())?;
        self.pos += 4;
        let hex = std::str::from_utf8(slice).map_err(|_| "non-ascii \\uXXXX escape".to_string())?;
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex escape \\u{hex}"))
    }

    fn parse_i64(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return Err(format!("expected integer at byte {start}"));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid integer bytes".to_string())?;
        s.parse::<i64>()
            .map_err(|_| format!("invalid integer '{s}'"))
    }

    fn parse_actions(&mut self) -> Result<Vec<(String, String)>, String> {
        self.expect_byte(b'[')?;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(out);
        }
        loop {
            self.skip_ws();
            self.expect_byte(b'[')?;
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b',')?;
            self.skip_ws();
            let label = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b']')?;
            out.push((key, label));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(format!(
                        "expected ',' or ']' in actions array at byte {}, found {:?}",
                        self.pos,
                        other.map(|b| b as char)
                    ));
                }
            }
        }
        Ok(out)
    }

    fn skip_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(format!("malformed object at byte {}", self.pos)),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(format!("malformed array at byte {}", self.pos)),
                    }
                }
            }
            Some(b't') if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'f') if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") => {
                self.pos += 5;
                Ok(())
            }
            Some(b'n') if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                while let Some(b) = self.peek() {
                    if matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(())
            }
            other => Err(format!(
                "unexpected JSON value at byte {}: {:?}",
                self.pos,
                other.map(|b| b as char)
            )),
        }
    }
}

/// Computes the display timeout for a notification banner.
/// Critical (`urgency >= 2`) or explicit `timeout_ms == 0` stays until user dismissal (`None`).
pub fn banner_timeout_for(note: &NotifyNote) -> Option<Duration> {
    if note.urgency >= 2 || note.timeout_ms == 0 {
        None
    } else if note.timeout_ms > 0 {
        Some(Duration::from_millis(note.timeout_ms as u64))
    } else {
        Some(DEFAULT_BANNER_TIMEOUT)
    }
}

/// One active notification banner displayed at top-right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBanner {
    pub note: NotifyNote,
    /// `true` for internal shell error banners (not backed by `favor-notifyd`).
    pub is_local: bool,
    /// Monotonic deadline when this banner auto-dismisses (`None` = sticky until closed).
    pub expires_at: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingBanner {
    note: NotifyNote,
    is_local: bool,
}

/// Queue of top-right notification banners: shows up to `MAX_VISIBLE_BANNERS` concurrently,
/// queues overflow, handles replacements, DND filtering, and exact expiration deadlines.
#[derive(Debug, Default)]
pub struct BannerQueue {
    visible: Vec<ActiveBanner>,
    pending: VecDeque<PendingBanner>,
    next_local_id: u32,
    /// The pointer rests on the banners since then: they wait.
    held_since: Option<Duration>,
    /// On touch devices one banner shows at a time: a newer one takes the place of the older.
    single: bool,
    /// Programs whose banner was pushed up and away, and until when they send none.
    snoozed: Vec<(String, Duration)>,
}

/// What is left of a banner's time, at the least, after the pointer has gone from it.
const AFTER_HOLD: Duration = Duration::from_millis(1500);

/// How long a program shows no banner after one was pushed up (`heads_up_default_snooze_length_ms`).
const SNOOZE: Duration = Duration::from_secs(60);

impl BannerQueue {
    pub fn new() -> Self {
        Self {
            visible: Vec::new(),
            pending: VecDeque::new(),
            next_local_id: 0xF000_0000,
            held_since: None,
            single: false,
            snoozed: Vec::new(),
        }
    }

    pub fn set_single(&mut self, single: bool) {
        self.single = single;
    }

    /// The banners are pushed up: they go, their notes stay in the list, and their programs show
    /// no other for a minute. `snooze` is false when they only make room for the open list.
    pub fn put_away(&mut self, snooze: bool, now: Duration) {
        if snooze {
            self.snoozed.retain(|(_, until)| *until > now);
            for b in self.visible.iter().filter(|b| !b.is_local) {
                self.snoozed.retain(|(app, _)| *app != b.note.app);
                self.snoozed.push((b.note.app.clone(), now + SNOOZE));
            }
        }
        self.visible.clear();
        self.pending.clear();
        self.held_since = None;
    }

    pub fn visible(&self) -> &[ActiveBanner] {
        &self.visible
    }

    /// The pointer came to the banners or left them: while it is there none of them goes away,
    /// and afterwards each has the time it had left. Returns `true` if anything changed.
    pub fn hold(&mut self, held: bool, now: Duration) -> bool {
        match (held, self.held_since) {
            (true, None) => self.held_since = Some(now),
            (false, Some(since)) => {
                self.held_since = None;
                let waited = now.saturating_sub(since);
                for b in &mut self.visible {
                    if let Some(at) = b.expires_at.as_mut() {
                        *at = (*at + waited).max(now + AFTER_HOLD);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    pub fn is_shown(&self, id: u32, is_local: bool) -> bool {
        self.visible.iter().any(|b| b.note.id == id && b.is_local == is_local)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty() && self.pending.is_empty()
    }

    /// Enqueues a notification from `favor-notifyd`. Returns `true` if visible banners changed.
    pub fn push_remote(&mut self, note: NotifyNote, now: Duration, dnd: bool) -> bool {
        if dnd && note.urgency < 2 {
            return false;
        }
        let snoozed = self.snoozed.iter().any(|(app, until)| *app == note.app && *until > now);
        if snoozed && note.urgency < 2 && !self.is_shown(note.id, false) {
            return false;
        }
        self.push_inner(note, false, now)
    }

    /// The person asked for a note of the list: its banner comes, or leaves if it is there.
    /// Neither Do Not Disturb nor a put away program matters here.
    pub fn bring(&mut self, note: NotifyNote, now: Duration) {
        let local = note.id >= 0xF000_0000;
        if self.is_shown(note.id, local) {
            self.close(note.id, local, now);
        } else {
            self.push_inner(note, local, now);
        }
    }

    /// Enqueues a rich local shell notification banner (e.g. screenshot/recording saved with
    /// thumbnail and action buttons). Returns the allocated local notification id.
    pub fn push_local_note(&mut self, mut note: NotifyNote, now: Duration) -> u32 {
        let id = self.next_local_id;
        self.next_local_id = self.next_local_id.wrapping_add(1).max(0xF000_0000);
        note.id = id;
        self.push_inner(note, true, now);
        id
    }

    /// Enqueues a local shell banner (e.g. hardware tile error). Always shown (even under DND).
    pub fn push_local_error(&mut self, app: String, summary: String, body: String, now: Duration) -> u32 {
        let id = self.next_local_id;
        self.next_local_id = self.next_local_id.wrapping_add(1).max(0xF000_0000);
        let note = NotifyNote {
            id,
            app,
            icon: "dialog-error".to_string(),
            summary,
            body,
            actions: Vec::new(),
            urgency: 1,
            timeout_ms: ERROR_BANNER_TIMEOUT.as_millis() as i32,
            ..NotifyNote::default()
        };
        self.push_inner(note, true, now);
        id
    }

    fn push_inner(&mut self, note: NotifyNote, is_local: bool, now: Duration) -> bool {
        let expires_at = banner_timeout_for(&note).map(|d| now.saturating_add(d));

        // Replace existing visible banner with matching (id, is_local).
        if let Some(existing) = self
            .visible
            .iter_mut()
            .find(|b| b.note.id == note.id && b.is_local == is_local)
        {
            existing.note = note;
            existing.expires_at = expires_at;
            return true;
        }

        // Replace existing queued banner if still waiting.
        if let Some(existing) = self
            .pending
            .iter_mut()
            .find(|b| b.note.id == note.id && b.is_local == is_local)
        {
            existing.note = note;
            return false;
        }

        if self.single && self.held_since.is_none() {
            self.visible.retain(|b| b.expires_at.is_none());
        }
        if self.visible.len() < MAX_VISIBLE_BANNERS {
            self.visible.insert(
                0,
                ActiveBanner {
                    note,
                    is_local,
                    expires_at,
                },
            );
            true
        } else {
            self.pending.push_back(PendingBanner { note, is_local });
            false
        }
    }

    /// Removes a banner by `(id, is_local)` from visible or pending lists and promotes queued items.
    pub fn close(&mut self, id: u32, is_local: bool, now: Duration) -> bool {
        let vis_before = self.visible.len();
        self.visible
            .retain(|b| !(b.note.id == id && b.is_local == is_local));
        self.pending
            .retain(|b| !(b.note.id == id && b.is_local == is_local));
        let mut changed = self.visible.len() != vis_before;
        changed |= self.promote_pending(now);
        changed
    }

    /// Removes a remote (`favor-notifyd`) banner by id.
    pub fn close_remote(&mut self, id: u32, now: Duration) -> bool {
        self.close(id, false, now)
    }

    /// Hides all non-critical remote banners when Do Not Disturb is turned on.
    pub fn hide_non_critical(&mut self, now: Duration) -> bool {
        let vis_before = self.visible.len();
        self.visible.retain(|b| b.is_local || b.note.urgency >= 2);
        self.pending.retain(|b| b.is_local || b.note.urgency >= 2);
        let mut changed = self.visible.len() != vis_before;
        changed |= self.promote_pending(now);
        changed
    }

    /// The list is in sight: a note that stands there needs no banner over it.
    pub fn leave_to_list(&mut self, list: &NotificationHistory) {
        self.visible.retain(|b| !list.contains(b.note.id));
        self.pending.retain(|b| !list.contains(b.note.id));
    }

    /// Drops expired banners at `now` and promotes pending items. Returns `true` if visible list changed.
    pub fn tick(&mut self, now: Duration) -> bool {
        if self.held_since.is_some() {
            return false;
        }
        let vis_before = self.visible.len();
        self.visible
            .retain(|b| b.expires_at.is_none_or(|deadline| now < deadline));
        let mut changed = self.visible.len() != vis_before;
        changed |= self.promote_pending(now);
        changed
    }

    /// Returns the shortest remaining duration until any visible banner expires.
    pub fn next_expiry(&self, now: Duration) -> Option<Duration> {
        if self.held_since.is_some() {
            return None;
        }
        self.visible
            .iter()
            .filter_map(|b| b.expires_at)
            .map(|deadline| deadline.saturating_sub(now))
            .min()
    }

    fn promote_pending(&mut self, now: Duration) -> bool {
        let mut promoted = false;
        while self.visible.len() < MAX_VISIBLE_BANNERS {
            let Some(next) = self.pending.pop_front() else {
                break;
            };
            let expires_at = banner_timeout_for(&next.note).map(|d| now.saturating_add(d));
            self.visible.push(ActiveBanner {
                note: next.note,
                is_local: next.is_local,
                expires_at,
            });
            promoted = true;
        }
        promoted
    }
}

/// Stored notification history displayed in `CalendarPopover` (newest first) + unread badge count.
#[derive(Debug, Default)]
pub struct NotificationHistory {
    items: VecDeque<NotifyNote>,
    unread: HashSet<u32>,
    /// The person wants the last day kept.
    log: Option<NoteLog>,
    logs: Option<bool>,
}

fn seconds_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl NotificationHistory {
    /// As chosen in Settings; turned off, nothing of it stays.
    pub fn keep_log(&mut self, on: bool) {
        if self.logs.replace(on) != Some(on) {
            let file = note_log::file();
            if let Some(file) = file.as_deref().filter(|_| !on) {
                note_log::forget(file);
            }
            self.log = file.filter(|_| on).map(NoteLog::new);
        }
    }

    /// Takes a note out that will come back.
    pub fn put_to_sleep(&mut self, id: u32) {
        let log = self.log.take();
        self.remove(id);
        self.log = log;
    }

    fn log_gone(&mut self, which: impl Fn(&NotifyNote) -> bool) {
        if let Some(log) = self.log.as_mut() {
            for n in self.items.iter().rev().filter(|n| which(n)) {
                log.gone(n.id, n.time, seconds_now());
            }
        }
    }

    pub fn items(&self) -> &VecDeque<NotifyNote> {
        &self.items
    }

    pub fn unread(&self) -> u32 {
        self.unread.len() as u32
    }

    /// Unread notes by program, for the counters of the dock: `(desktop id, name, count)`.
    pub fn unread_by_program(&self) -> Vec<(String, String, u32)> {
        let mut out: Vec<(String, String, u32)> = Vec::new();
        for n in self.items.iter().filter(|n| self.unread.contains(&n.id)) {
            match out.iter_mut().find(|(d, a, _)| *d == n.desktop && *a == n.app) {
                Some((.., count)) => *count += 1,
                None => out.push((n.desktop.clone(), n.app.clone(), 1)),
            }
        }
        out
    }

    /// Unread notes, newest first.
    pub fn unread_items(&self) -> Vec<&NotifyNote> {
        self.items.iter().filter(|n| self.unread.contains(&n.id)).collect()
    }

    pub fn get(&self, id: u32) -> Option<&NotifyNote> {
        self.items.iter().find(|n| n.id == id)
    }

    pub fn contains(&self, id: u32) -> bool {
        self.items.iter().any(|n| n.id == id)
    }

    pub fn mark_all_read(&mut self) {
        self.unread.clear();
    }

    /// Replaces history from a `list` snapshot (preserving newest-first order from `favor-notifyd`).
    pub fn replace_all(&mut self, notes: Vec<NotifyNote>) {
        self.items.clear();
        for n in notes.into_iter().take(MAX_HISTORY) {
            self.items.push_back(n);
        }
    }

    /// Inserts or replaces a notification at the front (newest first).
    /// Increments `unread` when `increment_unread` is `true` and the id was not already stored.
    pub fn upsert(&mut self, note: NotifyNote, increment_unread: bool) {
        let (id, existed) = (note.id, self.contains(note.id));
        let same = self.get(id).is_some_and(|o| note.value >= 0 || (&o.summary, &o.body) == (&note.summary, &note.body));
        if let Some(log) = self.log.as_mut().filter(|_| !same) {
            let n = note.clone();
            log.came(LoggedNote { id, time: n.time, app: n.app, desktop: n.desktop, summary: n.summary, body: n.body }, seconds_now());
        }
        // A running progress keeps its place in the list instead of jumping to the top.
        if let Some(at) = self.items.iter().position(|n| n.id == id && note.value >= 0) {
            self.items[at] = note;
        } else {
            self.items.retain(|n| n.id != id);
            self.items.push_front(note);
        }
        self.items.truncate(MAX_HISTORY);
        if increment_unread && !existed {
            self.unread.insert(id);
            // Notes the list had no room for are not waiting to be read.
            let items = &self.items;
            self.unread.retain(|u| items.iter().any(|n| n.id == *u));
        }
    }

    /// Removes notification `id`. Returns `true` if found.
    pub fn remove(&mut self, id: u32) -> bool {
        self.log_gone(|n| n.id == id);
        let before = self.items.len();
        self.items.retain(|n| n.id != id);
        self.unread.remove(&id);
        self.items.len() != before
    }

    pub fn clear(&mut self) {
        self.log_gone(|_| true);
        self.items.clear();
        self.unread.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_note(id: u32, urgency: u8, timeout_ms: i32) -> NotifyNote {
        NotifyNote {
            id,
            app: "TestApp".into(),
            icon: String::new(),
            summary: format!("Note {id}"),
            body: format!("Body {id}"),
            actions: vec![("default".into(), "Open".into())],
            urgency,
            timeout_ms,
            time: 1_700_000_000 + u64::from(id),
            sound: String::new(),
            ..NotifyNote::default()
        }
    }

    #[test]
    fn note_fields_of_later_services() {
        let n = parse_note_json(
            r#"{"id":5,"app":"A","image":"/run/x.png","desktop":"org.a","value":40,"transient":1,"resident":0,"new":[1]}"#,
        );
        // Unknown fields are skipped, missing ones keep their defaults.
        let n = n.unwrap();
        assert_eq!((n.image.as_str(), n.desktop.as_str(), n.value, n.transient, n.resident), ("/run/x.png", "org.a", 40, true, false));
        assert_eq!(parse_note_json(r#"{"id":6}"#).unwrap(), NotifyNote { id: 6, ..NotifyNote::default() });
    }

    #[test]
    fn a_note_knows_its_program() {
        let n = NotifyNote { app: "Telegram Desktop".into(), ..NotifyNote::default() };
        assert!(n.is_from("org.telegram.desktop", "Telegram Desktop", "x"));
        assert!(!n.is_from("firefox", "Firefox", "firefox"));
        // The desktop id is the last word: the name in the note may be anything.
        let n = NotifyNote { app: "Firefox".into(), desktop: "org.telegram.desktop".into(), ..NotifyNote::default() };
        assert!(n.is_from("org.telegram.desktop.desktop", "", ""));
        assert!(!n.is_from("firefox", "Firefox", "firefox"));
        assert!(!NotifyNote::default().is_from("", "", ""));
    }

    #[test]
    fn banners_wait_under_the_pointer() {
        let ms = Duration::from_millis;
        let mut q = BannerQueue::new();
        q.push_remote(sample_note(1, 1, 5000), ms(0), false);
        assert!(q.hold(true, ms(4000)) && !q.hold(true, ms(4500)));
        assert!(!q.tick(ms(9000)) && q.next_expiry(ms(9000)).is_none());
        assert!(q.hold(false, ms(10_000)));
        // One second was left: it gets the least time for reading.
        assert_eq!(q.next_expiry(ms(10_000)), Some(AFTER_HOLD));
        assert!(q.tick(ms(11_500)));
    }

    #[test]
    fn an_asked_for_note_comes_and_leaves() {
        let mut q = BannerQueue::new();
        let now = Duration::from_secs(1);
        q.bring(sample_note(7, 1, -1), now);
        assert!(q.is_shown(7, false));
        q.bring(sample_note(7, 1, -1), now);
        assert!(!q.is_shown(7, false));
    }

    #[test]
    fn unread_by_program_and_quiet_progress() {
        let mut h = NotificationHistory::default();
        let from = |id: u32, app: &str| NotifyNote { app: app.into(), ..sample_note(id, 1, -1) };
        h.upsert(from(1, "A"), true);
        h.upsert(from(2, "B"), true);
        h.upsert(from(3, "A"), true);
        h.upsert(from(4, "A"), false);
        assert_eq!(h.unread(), 3);
        let mut by = h.unread_by_program();
        by.sort();
        assert_eq!(by, [(String::new(), "A".into(), 2), (String::new(), "B".into(), 1)]);
        // Progress is updated in place.
        h.upsert(NotifyNote { value: 50, ..from(2, "B") }, true);
        assert_eq!(h.items().iter().map(|n| n.id).collect::<Vec<_>>(), [4, 3, 2, 1]);
        h.remove(3);
        assert_eq!(h.unread(), 2);
    }

    #[test]
    fn parses_notifyd_json_and_escapes() {
        let line = r#"show {"id":42,"app":"FavorOS \"OS\"","icon":"system-software-update","summary":"Привет \u043c\u0438\u0440","body":"Line 1\nLine 2\\path","actions":[["open","Открыть"],["later","Позже"]],"urgency":2,"timeout_ms":0,"time":1765090800}"#;
        let parsed = parse_server_line(line).expect("parse show line");
        match parsed {
            NotifyServerLine::Show(n) => {
                assert_eq!(n.id, 42);
                assert_eq!(n.app, "FavorOS \"OS\"");
                assert_eq!(n.icon, "system-software-update");
                assert_eq!(n.summary, "Привет мир");
                assert_eq!(n.body, "Line 1\nLine 2\\path");
                assert_eq!(
                    n.actions,
                    vec![
                        ("open".to_string(), "Открыть".to_string()),
                        ("later".to_string(), "Позже".to_string()),
                    ]
                );
                assert_eq!(n.urgency, 2);
                assert_eq!(n.timeout_ms, 0);
                assert_eq!(n.time, 1765090800);
            }
            other => panic!("expected Show, got {other:?}"),
        }

        assert_eq!(parse_server_line("close 7").unwrap(), NotifyServerLine::Close(7));
        assert_eq!(parse_server_line("dnd 1").unwrap(), NotifyServerLine::Dnd(true));
        assert_eq!(parse_server_line("dnd 0").unwrap(), NotifyServerLine::Dnd(false));
        assert_eq!(parse_server_line("end").unwrap(), NotifyServerLine::End);
        assert_eq!(parse_server_line("ok").unwrap(), NotifyServerLine::Ok);
    }

    #[test]
    fn parses_json_with_negative_timeout_and_unknown_fields() {
        let json = r#"{"id":1,"app":"notify-send","icon":"","summary":"Hi","body":"Test","actions":[],"urgency":1,"timeout_ms":-1,"time":10,"extra":{"a":[1,true,null]}}"#;
        let n = parse_note_json(json).expect("parse with extra fields");
        assert_eq!(n.id, 1);
        assert_eq!(n.timeout_ms, -1);
        assert_eq!(banner_timeout_for(&n), Some(DEFAULT_BANNER_TIMEOUT));
    }

    #[test]
    fn banner_queue_handles_timeouts_critical_overflow_and_dnd() {
        let mut q = BannerQueue::new();
        let t0 = Duration::from_secs(10);

        // Push 4 banners -> 3 visible, 1 queued.
        assert!(q.push_remote(sample_note(1, 1, -1), t0, false));
        assert!(q.push_remote(sample_note(2, 1, 2000), t0, false));
        assert!(q.push_remote(sample_note(3, 2, -1), t0, false)); // critical -> never expires
        assert!(!q.push_remote(sample_note(4, 1, 3000), t0, false)); // queued
        assert_eq!(q.visible().len(), 3);
        assert_eq!(q.pending_len(), 1);
        assert_eq!(q.next_expiry(t0), Some(Duration::from_secs(2)));

        // At t0 + 2s: banner 2 expires, banner 4 is promoted with 3s timeout (t0 + 5s).
        assert!(q.tick(t0 + Duration::from_secs(2)));
        assert_eq!(q.visible().len(), 3);
        assert_eq!(q.pending_len(), 0);
        assert!(q.visible().iter().any(|b| b.note.id == 4));
        assert!(!q.visible().iter().any(|b| b.note.id == 2));

        // At t0 + 5s: banners 1 and 4 expire, critical banner 3 remains sticky!
        assert!(q.tick(t0 + Duration::from_secs(5)));
        assert_eq!(q.visible().len(), 1);
        assert_eq!(q.visible()[0].note.id, 3);
        assert_eq!(q.next_expiry(t0 + Duration::from_secs(5)), None);

        // Under DND: normal banner is suppressed, critical banner is shown.
        assert!(!q.push_remote(sample_note(5, 1, -1), t0 + Duration::from_secs(6), true));
        assert!(q.push_remote(sample_note(6, 2, -1), t0 + Duration::from_secs(6), true));
        assert_eq!(q.visible().len(), 2);

        // Replacing an existing banner updates it in place without duplicating.
        let mut repl = sample_note(6, 2, -1);
        repl.summary = "Updated 6".into();
        assert!(q.push_remote(repl, t0 + Duration::from_secs(7), true));
        assert_eq!(q.visible().len(), 2);
        assert_eq!(
            q.visible().iter().find(|b| b.note.id == 6).unwrap().note.summary,
            "Updated 6"
        );

        // Remote close removes critical banner.
        assert!(q.close_remote(3, t0 + Duration::from_secs(8)));
        assert_eq!(q.visible().len(), 1);
    }

    #[test]
    fn dnd_hides_non_critical_but_keeps_local_errors_and_critical() {
        let mut q = BannerQueue::new();
        let t0 = Duration::from_secs(1);
        q.push_remote(sample_note(1, 1, -1), t0, false);
        q.push_remote(sample_note(2, 2, -1), t0, false);
        let err_id = q.push_local_error("Wi-Fi".into(), "Error".into(), "No adapter".into(), t0);
        assert_eq!(q.visible().len(), 3);

        assert!(q.hide_non_critical(t0));
        assert_eq!(q.visible().len(), 2);
        assert!(q.visible().iter().any(|b| b.note.id == 2));
        assert!(q.visible().iter().any(|b| b.note.id == err_id && b.is_local));
    }

    #[test]
    fn the_last_day_is_written_down() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes-history");
        let now = seconds_now();
        let note = |id: u32| NotifyNote { time: now + u64::from(id), ..sample_note(id, 1, -1) };
        let mut h = NotificationHistory { log: Some(NoteLog::new(file.clone())), ..Default::default() };
        for id in 1..=4 {
            h.upsert(note(id), true);
        }
        h.upsert(NotifyNote { body: "new".into(), ..note(2) }, true);
        h.remove(1);
        h.put_to_sleep(3);
        assert_eq!(h.items().len(), 2);
        h.clear();
        let kept = note_log::read(&file, now);
        assert_eq!(kept.notes.iter().map(|n| n.id).collect::<Vec<_>>(), [4, 3, 2, 1]);
        assert_eq!(kept.notes[2].body, "new");
        assert_eq!(kept.dismissed.iter().map(|n| n.id).collect::<Vec<_>>(), [2, 4, 1], "not the one that sleeps");
    }

    #[test]
    fn history_keeps_newest_first_and_tracks_unread() {
        let mut h = NotificationHistory::default();
        h.upsert(sample_note(1, 1, -1), true);
        h.upsert(sample_note(2, 1, -1), true);
        assert_eq!(h.unread(), 2);
        assert_eq!(h.items()[0].id, 2);
        assert_eq!(h.items()[1].id, 1);

        // Replacing id=1 moves it to front without inflating unread.
        let mut n1 = sample_note(1, 1, -1);
        n1.summary = "Replaced".into();
        h.upsert(n1, true);
        assert_eq!(h.items()[0].id, 1);
        assert_eq!(h.unread(), 2);

        h.mark_all_read();
        assert_eq!(h.unread(), 0);
        assert!(h.remove(1));
        assert_eq!(h.items().len(), 1);
        h.clear();
        assert!(h.items().is_empty());
    }

    #[test]
    fn on_touch_one_banner_shows_and_one_pushed_up_keeps_its_program_quiet() {
        let note = |id: u32, app: &str| NotifyNote { id, app: app.into(), urgency: 1, timeout_ms: -1, ..NotifyNote::default() };
        let at = Duration::from_secs;
        let mut q = BannerQueue::new();
        q.set_single(true);
        q.push_remote(note(1, "mail"), at(1), false);
        q.push_remote(note(2, "chat"), at(2), false);
        assert_eq!(q.visible().iter().map(|b| b.note.id).collect::<Vec<_>>(), [2]);
        q.put_away(true, at(3));
        assert!(q.is_empty());
        assert!(!q.push_remote(note(3, "chat"), at(10), false));
        assert!(q.push_remote(note(4, "mail"), at(10), false));
        assert!(q.push_remote(NotifyNote { urgency: 2, ..note(5, "chat") }, at(11), false));
        q.put_away(false, at(12));
        assert!(q.push_remote(note(6, "chat"), at(64), false));
    }
}
