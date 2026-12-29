//! Panel side of the system tray: reads what favor-tray (the StatusNotifierWatcher running as
//! the desktop user) publishes, and forwards clicks and menu choices to it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::ui::{MenuItem, TrayIcon};
use serde::Deserialize;
use slint::{Image, SharedString};

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Entry {
    pub key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tooltip: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub item_is_menu: bool,
    #[serde(default)]
    pub has_menu: bool,
}

#[derive(Deserialize)]
struct State {
    items: Vec<Entry>,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct MenuNode {
    pub id: i32,
    #[serde(default)]
    pub label: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub separator: bool,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub children: Vec<MenuNode>,
}

fn yes() -> bool {
    true
}

/// A tray menu as shown: rows plus the dbusmenu ids behind them.
pub struct BuiltMenu {
    pub items: Vec<MenuItem>,
    pub submenus: HashMap<usize, Vec<MenuItem>>,
    pub ids: Vec<i32>,
    pub sub_ids: HashMap<usize, Vec<i32>>,
}

#[derive(Default)]
pub struct Tray {
    dir: Option<PathBuf>,
    stamp: Option<SystemTime>,
    pub entries: Vec<Entry>,
    icons: HashMap<String, (Option<SystemTime>, Image)>,
    badges_stamp: Option<SystemTime>,
    player_stamp: Option<SystemTime>,
}

/// The program that plays music or video (`player.json` of favor-tray).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    /// Its name on the bus, for commands.
    pub name: String,
    pub title: String,
    pub artist: String,
    pub art: Image,
    pub playing: bool,
    pub can_next: bool,
    pub can_previous: bool,
    /// The larger picture and its colour (`0xRRGGBB`, 0 = none).
    pub cover: Image,
    pub tint: u32,
    /// Where it was in the song at `at` (since 1970), and its length, in milliseconds.
    pub position: i64,
    pub at: i64,
    pub length: i64,
    pub can_seek: bool,
    /// Its process, 0 = not known.
    pub pid: u32,
}

impl Player {
    /// Whether it is the program with the window of `app_id` and `pid`.
    pub fn is_of(&self, app_id: &str, pid: Option<i32>) -> bool {
        if self.pid != 0 && pid.is_some_and(|p| p as u32 == self.pid) {
            return true;
        }
        // In a sandbox another process speaks for it: by its name.
        let name = self.name.strip_prefix("org.mpris.MediaPlayer2.").unwrap_or(&self.name);
        let name = name.split(".instance").next().unwrap_or(name);
        let last = app_id.rsplit('.').next().unwrap_or(app_id);
        !name.is_empty() && (name.eq_ignore_ascii_case(app_id) || name.eq_ignore_ascii_case(last))
    }

    /// A song for pictures of the shell and its checks.
    #[doc(hidden)]
    pub fn sample() -> Self {
        let mut cover = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(240, 240);
        for (i, p) in cover.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = ((i % 240) as f32 / 240.0, (i / 240) as f32 / 240.0);
            let sun = ((x - 0.6).hypot(y - 0.45) < 0.2) as u8 as f32;
            *p = slint::Rgba8Pixel::new((230.0 - 90.0 * y + 25.0 * sun) as u8, (90.0 * (1.0 - y) + 110.0 * sun + 20.0) as u8, (60.0 + 90.0 * y) as u8, 255);
        }
        Self {
            name: "org.mpris.MediaPlayer2.spotify".into(),
            title: "Океан Ельзи — Без бою".into(),
            artist: "Gloria".into(),
            playing: true,
            can_next: true,
            can_previous: true,
            cover: slint::Image::from_rgba8(cover),
            tint: 0xC8503C,
            position: 84_000,
            at: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
            length: 252_000,
            can_seek: true,
            ..Default::default()
        }
    }

    /// Where it is in the song now, in milliseconds.
    pub fn position_now(&self) -> i64 {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(self.at, |d| d.as_millis() as i64);
        let gone = if self.playing { (now - self.at).max(0) } else { 0 };
        (self.position + gone).clamp(0, self.length.max(0))
    }

    /// The colours of its card after the picture: the ground, what stands on it and the sign on that
    /// (`ColorScheme` of Android: tones of one colour). None for a grey picture or none.
    fn colours(&self) -> Option<[slint::Color; 3]> {
        if self.tint == 0 {
            return None;
        }
        let c = slint::Color::from_rgb_u8((self.tint >> 16) as u8, (self.tint >> 8) as u8, self.tint as u8).to_hsva();
        let tone = |s: f32, v: f32| slint::Color::from_hsva(c.hue, s, v, 1.0);
        Some([tone(c.saturation.min(0.55), 0.16), tone(c.saturation.min(0.32), 0.95), tone(c.saturation.min(0.7), 0.24)])
    }
}

/// The wavy line of a song that plays, `height` high, for a path 800 wide (`SeekBarTrack` of the
/// media card of SystemUI, Android Open Source Project, Apache License 2.0).
fn wave(height: f32) -> slint::SharedString {
    use std::fmt::Write;
    let mut path = String::from("M 0 0");
    for i in 0..80 {
        let _ = write!(path, " q 5 {:.2} 10 0", if i % 2 == 0 { -height } else { height });
    }
    path.into()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PlayerFile {
    name: String,
    title: String,
    artist: String,
    /// A PNG in the folder of favor-tray.
    art: String,
    playing: bool,
    can_next: bool,
    can_previous: bool,
    cover: String,
    tint: u32,
    position: i64,
    at: i64,
    length: i64,
    can_seek: bool,
    pid: u32,
}

#[derive(serde::Deserialize, Default)]
struct BadgesFile {
    #[serde(default)]
    badges: HashMap<String, u32>,
}

/// `/run/user/<uid of the desktop user>/favor-tray`.
fn tray_dir() -> Option<PathBuf> {
    let (_, uid, ..) = favor_config::session_account()?;
    Some(PathBuf::from(format!("/run/user/{uid}/favor-tray")))
}

fn menu_item(n: &MenuNode, separator_before: bool) -> MenuItem {
    MenuItem {
        title: SharedString::from(n.label.as_str()),
        icon: Image::default(),
        shortcut: SharedString::new(),
        danger: false,
        separator_before,
        enabled: n.enabled,
        has_submenu: !n.children.is_empty(),
        checked: n.checked.unwrap_or(false),
        is_tag_row: false,
        tag_mask: 0,
    }
}

/// Flattens separators into "separator before the next row"; deeper levels than one submenu
/// are folded into the submenu.
fn rows(nodes: &[MenuNode]) -> Vec<(MenuItem, &MenuNode)> {
    let mut out = vec![];
    let mut sep = false;
    for n in nodes {
        if n.separator {
            sep = !out.is_empty();
            continue;
        }
        out.push((menu_item(n, sep), n));
        sep = false;
    }
    out
}

pub fn build_menu(nodes: &[MenuNode]) -> BuiltMenu {
    let mut m = BuiltMenu { items: vec![], submenus: HashMap::new(), ids: vec![], sub_ids: HashMap::new() };
    for (i, (item, node)) in rows(nodes).into_iter().enumerate() {
        if !node.children.is_empty() {
            let sub = rows(&node.children);
            m.sub_ids.insert(i, sub.iter().map(|(_, n)| n.id).collect());
            m.submenus.insert(i, sub.into_iter().map(|(it, _)| it).collect());
        }
        m.ids.push(node.id);
        m.items.push(item);
    }
    m
}

impl Tray {
    /// Unread counters for the dock when favor-tray published a change (`badges.json`).
    pub fn poll_badges(&mut self) -> Option<HashMap<String, u32>> {
        let dir = self.dir.clone().or_else(tray_dir)?;
        let file = dir.join("badges.json");
        let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if stamp == self.badges_stamp {
            return None;
        }
        self.badges_stamp = stamp;
        let f: BadgesFile = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Some(f.badges)
    }

    /// What plays now, when favor-tray published a change: `Some(None)` = nothing any more.
    pub fn poll_player(&mut self) -> Option<Option<Player>> {
        let dir = self.dir.clone().or_else(tray_dir)?;
        let file = dir.join("player.json");
        let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if stamp == self.player_stamp {
            return None;
        }
        self.player_stamp = stamp;
        let f: PlayerFile = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if f.name.is_empty() {
            return Some(None);
        }
        let art = if f.art.is_empty() { Image::default() } else { self.icon(&f.art) };
        let cover = if f.cover.is_empty() { Image::default() } else { self.icon(&f.cover) };
        Some(Some(Player {
            name: f.name,
            title: f.title,
            artist: f.artist,
            art,
            playing: f.playing,
            can_next: f.can_next,
            can_previous: f.can_previous,
            cover,
            tint: f.tint,
            position: f.position,
            at: f.at,
            length: f.length,
            can_seek: f.can_seek,
            pid: f.pid,
        }))
    }

    /// New icons for the panel when favor-tray published a change (cheap stat otherwise).
    pub fn poll(&mut self) -> Option<Vec<TrayIcon>> {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        let dir = self.dir.clone()?;
        let file = dir.join("items.json");
        let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if stamp == self.stamp {
            return None;
        }
        self.stamp = stamp;
        let entries: Vec<Entry> = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<State>(&t).ok())
            .map(|s| s.items)
            .unwrap_or_default();
        self.entries = entries.into_iter().filter(|e| e.status != "Passive").collect();
        let entries = self.entries.clone();
        let icons = entries
            .iter()
            .map(|e| TrayIcon {
                key: e.key.as_str().into(),
                icon: self.icon(&e.icon),
                tooltip: if e.tooltip.is_empty() { e.title.as_str().into() } else { e.tooltip.as_str().into() },
                attention: e.status == "NeedsAttention",
            })
            .collect();
        Some(icons)
    }

    fn icon(&mut self, path: &str) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((t, img)) = self.icons.get(path) {
            if *t == mtime {
                return img.clone();
            }
        }
        let img = Image::load_from_path(std::path::Path::new(path)).unwrap_or_default();
        self.icons.insert(path.to_string(), (mtime, img.clone()));
        img
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// favor-tray's control socket, to ask it from another thread with [`ask`].
    pub fn ctl_path(&mut self) -> Option<PathBuf> {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        Some(self.dir.as_ref()?.join("ctl"))
    }

    /// Fire-and-forget request (activation, clicks): never blocks the event loop.
    pub fn send_async(&mut self, line: String) {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        if let Some(dir) = self.dir.clone() {
            std::thread::spawn(move || {
                let _ = send(&dir.join("ctl"), &line, Duration::from_secs(3));
            });
        }
    }
}

/// One request to favor-tray's control socket (blocking: call it off the event loop).
pub fn ask(sock: &std::path::Path, line: &str, timeout: Duration) -> Option<String> {
    send(sock, line, timeout)
}

fn send(sock: &std::path::Path, line: &str, timeout: Duration) -> Option<String> {
    let mut s = UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    writeln!(s, "{line}").ok()?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).ok()?;
    Some(reply.trim().to_string())
}

/// Shows in a window of the shell what `player` plays; none closes the player.
pub fn show_player(st: &crate::ui::ShellState<'_>, player: Option<&Player>) {
    // The names stay while the part closes.
    st.set_player(player.map_or("", |p| p.name.as_str()).into());
    if let Some(p) = player {
        st.set_player_title(p.title.as_str().into());
        st.set_player_artist(p.artist.as_str().into());
        st.set_player_art(p.art.clone());
        st.set_player_playing(p.playing);
        st.set_player_can_next(p.can_next);
        st.set_player_can_previous(p.can_previous);
        st.set_player_cover(p.cover.clone());
        let colours = p.colours();
        st.set_player_tinted(colours.is_some());
        if let Some([ground, ink, sign]) = colours {
            st.set_player_ground(ground);
            st.set_player_ink(ink);
            st.set_player_sign(sign);
        }
        st.set_player_length(p.length as f32);
        st.set_player_can_seek(p.can_seek && p.length > 0);
        st.set_player_position(p.position_now() as f32);
        st.set_player_told(st.get_player_told().wrapping_add(1));
    }
}

/// `tell` gets the program that plays and which button of the player was pressed.
pub fn on_player_command<C>(st: &crate::ui::ShellState<'_>, ui: slint::Weak<C>, tell: impl Fn(String, String) + 'static)
where
    C: slint::ComponentHandle + 'static,
    for<'a> crate::ui::ShellState<'a>: slint::Global<'a, C>,
{
    st.on_player_wave(wave);
    st.on_player_command(move |command| {
        let Some(ui) = ui.upgrade() else { return };
        let st = ui.global::<crate::ui::ShellState>();
        // Seen at once; the program confirms it a moment later.
        if command == "toggle" {
            st.set_player_playing(!st.get_player_playing());
        }
        tell(st.get_player().into(), command.into());
    });
}

/// Whether a window of the program `app_id` belongs to the player `name`
/// (`org.mpris.MediaPlayer2.spotify` and `com.spotify.Client` or `spotify`).
pub fn is_window_of_player(name: &str, app_id: &str) -> bool {
    let of = name.strip_prefix("org.mpris.MediaPlayer2.").unwrap_or(name).to_lowercase();
    let app = app_id.to_lowercase();
    let of = of.split(".instance").next().unwrap_or_default();
    !of.is_empty() && (app == of || app.split('.').any(|p| p == of))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_knows_its_window() {
        let p = |name: &str, pid| Player { name: format!("org.mpris.MediaPlayer2.{name}"), pid, ..Player::default() };
        assert!(p("chromium.instance12", 12).is_of("FavorBrowser", Some(12)));
        assert!(p("firefox.instance_1_9", 0).is_of("org.mozilla.firefox", Some(7)));
        assert!(p("mpv", 5).is_of("mpv", None));
        assert!(!p("spotify", 5).is_of("mpv", Some(6)) && !p("", 0).is_of("", None));
    }

    #[test]
    fn the_song_goes_on_between_the_news() {
        let mut p = Player::sample();
        p.at -= 10_000;
        assert!((94_000..95_000).contains(&p.position_now()));
        p.playing = false;
        assert_eq!(p.position_now(), 84_000);
        (p.playing, p.at) = (true, 0);
        assert_eq!(p.position_now(), p.length);
        assert!(p.colours().is_some());
        p.tint = 0;
        assert!(p.colours().is_none());
        assert!(wave(6.0).starts_with("M 0 0 q 5 -6.00 10 0 q 5 6.00 10 0"));
    }

    #[test]
    fn menus_with_separators_and_submenus() {
        let nodes: Vec<MenuNode> = serde_json::from_str(
            r#"[{"id":1,"label":"Open","enabled":true,"separator":false,"checked":null,"children":[]},
                {"id":2,"label":"","enabled":true,"separator":true,"checked":null,"children":[]},
                {"id":3,"label":"Status","enabled":true,"separator":false,"checked":null,"children":[
                    {"id":4,"label":"Online","enabled":true,"separator":false,"checked":true,"children":[]}]},
                {"id":5,"label":"Quit","enabled":true,"separator":false,"checked":null,"children":[]}]"#,
        )
        .unwrap();
        let m = build_menu(&nodes);
        assert_eq!(m.ids, vec![1, 3, 5]);
        assert!(m.items[1].separator_before);
        assert!(m.items[1].has_submenu);
        assert_eq!(m.sub_ids[&1], vec![4]);
        assert!(m.submenus[&1][0].checked);
    }
}
