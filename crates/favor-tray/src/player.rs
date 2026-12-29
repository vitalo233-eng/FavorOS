//! The program that plays music or video now (MPRIS: browsers, players, Spotify, Telegram), for
//! the player in the dock. Written to `player.json` beside `items.json`:
//! `{"name": "org.mpris.MediaPlayer2.vlc", "title": …, "artist": …, "art": "<png>", "playing": …}`,
//! where it is in the song (`position` at the time `at`, of `length`, all in milliseconds), and the
//! larger picture with its colour for the card in the shade; with an empty name when nothing plays. The picture is made small here, as the person: the
//! desktop (root) never opens files a program names.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use favor_config::players::Known;
use serde::Serialize;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// Side of the picture kept for the dock.
const ART: u32 = 96;
/// And for the card in the shade, which shows it across.
const COVER: u32 = 480;
/// A picture file larger than this is not a cover.
const ART_FILE_MAX: u64 = 16 << 20;

type Props = HashMap<String, OwnedValue>;

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
struct Playing {
    name: String,
    title: String,
    artist: String,
    art: String,
    playing: bool,
    can_next: bool,
    can_previous: bool,
    /// The larger picture and its colour (`0xRRGGBB`, 0 = grey or none).
    cover: String,
    tint: u32,
    /// Where it was in the song at the time `at`, and how long the song is, in milliseconds.
    position: i64,
    at: i64,
    length: i64,
    can_seek: bool,
    /// The process of the program, 0 = not known.
    pid: u32,
}

impl Playing {
    /// Keeps what was said before about the place in the song while it goes on from there: a new
    /// number each time would be a change each time.
    fn settle(&mut self, before: &Playing) {
        let same = self.name == before.name && self.title == before.title && self.playing == before.playing && self.length == before.length;
        let expected = before.position + if before.playing { self.at - before.at } else { 0 };
        if same && (self.position - expected).abs() < 1500 {
            (self.position, self.at) = (before.position, before.at);
        }
    }
}

fn number(p: &Props, key: &str) -> i64 {
    let Some(v) = p.get(key) else { return 0 };
    i64::try_from(v).ok().or_else(|| u64::try_from(v).ok().map(|n| n as i64)).or_else(|| f64::try_from(v).ok().map(|n| n as i64)).unwrap_or(0)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The colour a picture is of: the hue most of its bright and vivid points have.
fn tint_of(img: &image::RgbaImage) -> u32 {
    let mut bins = [(0f32, 0f32, 0f32, 0f32); 12];
    for p in img.pixels() {
        let [r, g, b] = [p[0], p[1], p[2]].map(|c| c as f32 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        if d < 0.08 || max < 0.12 {
            continue;
        }
        let hue = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
        let (w, bin) = (d * max, &mut bins[(hue * 2.0) as usize % 12]);
        *bin = (bin.0 + w, bin.1 + r * w, bin.2 + g * w, bin.3 + b * w);
    }
    let best = bins.iter().copied().max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or_default();
    if best.0 < img.width() as f32 * img.height() as f32 * 0.004 {
        return 0;
    }
    let c = |v: f32| (v / best.0 * 255.0).round().clamp(0.0, 255.0) as u32;
    (c(best.1) << 16 | c(best.2) << 8 | c(best.3)).max(1)
}

fn text(p: &Props, key: &str) -> String {
    p.get(key).and_then(|v| v.downcast_ref::<String>().ok()).unwrap_or_default()
}

fn flag(p: &Props, key: &str) -> bool {
    p.get(key).and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

fn short(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// `file:///tmp/a%20b.png` → `/tmp/a b.png`. Those on the net: [`fetch`].
fn art_file(url: &str) -> Option<PathBuf> {
    let path = url.strip_prefix("file://")?;
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    let path = PathBuf::from(String::from_utf8(out).ok()?);
    path.is_absolute().then_some(path)
}

/// What curl is told to load a cover (Spotify has them on the net only): `https` alone, a small
/// file, not for long. None for anything else.
fn fetch_config(url: &str, to: &Path) -> Option<String> {
    let plain = |s: &str| !s.chars().any(|c| c.is_control() || matches!(c, '"' | '\\'));
    let to = to.to_str()?;
    if !url.starts_with("https://") || url.len() > 2048 || !plain(url) || !plain(to) {
        return None;
    }
    Some(format!(
        "url = \"{url}\"\noutput = \"{to}\"\nsilent\nfail\ngloboff\nlocation\nmax-redirs = 3\nproto = \"=https\"\nproto-redir = \"=https\"\nconnect-timeout = 5\nmax-time = 15\nmax-filesize = {ART_FILE_MAX}\n"
    ))
}

/// Loads the cover at `url` into the file `to`.
fn fetch(url: &str, to: &Path) -> Option<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let config = fetch_config(url, to)?;
    let mut cmd = Command::new("curl");
    cmd.args(["-q", "--config", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let ca = "/etc/ssl/certs/ca-certificates.crt";
    if std::env::var_os("SSL_CERT_FILE").is_none() && Path::new(ca).is_file() {
        cmd.env("SSL_CERT_FILE", ca);
    }
    let mut child = cmd.spawn().ok()?;
    child.stdin.take()?.write_all(config.as_bytes()).ok()?;
    child.wait().ok()?.success().then_some(())
}

/// Makes the small square picture for the dock and the larger one for the shade; the colour of it.
fn small_art(from: &Path, to: &Path, cover: &Path) -> Option<u32> {
    let meta = std::fs::metadata(from).ok()?;
    if !meta.is_file() || meta.len() > ART_FILE_MAX {
        return None;
    }
    let mut reader = image::ImageReader::open(from).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    let whole = reader.decode().ok()?;
    let small = whole.resize_to_fill(ART, ART, image::imageops::FilterType::Triangle).to_rgba8();
    let large = whole.resize_to_fill(COVER, COVER, image::imageops::FilterType::Triangle).to_rgba8();
    for (img, to) in [(&large, cover), (&small, to)] {
        let tmp = to.with_extension("tmp");
        img.save_with_format(&tmp, image::ImageFormat::Png).ok()?;
        std::fs::rename(tmp, to).ok()?;
    }
    Some(tint_of(&small))
}

/// The name a program says of itself and its menu entry. Browsers and programs made of one all
/// have the same name on the bus.
fn who(conn: &Connection, name: &str) -> Known {
    let get = |key: &str| {
        let reply = conn.call_method(Some(name), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &("org.mpris.MediaPlayer2", key)).ok()?;
        reply.body().deserialize::<OwnedValue>().ok()?.downcast_ref::<String>().ok()
    };
    named(name, &get("Identity").unwrap_or_default(), &get("DesktopEntry").unwrap_or_default())
}

fn named(name: &str, identity: &str, desktop: &str) -> Known {
    let identity = short(identity);
    let desktop = short(desktop);
    Known {
        name: if identity.is_empty() { Volumes::program(name) } else { identity },
        desktop: desktop.strip_suffix(".desktop").unwrap_or(&desktop).to_string(),
    }
}

/// Which programs are there, which of them the person took out of the player.
struct Programs {
    file: PathBuf,
    known: Vec<Known>,
    /// By the name on the bus, asked once.
    names: HashMap<String, Known>,
    root: PathBuf,
    watcher: favor_config::Watcher,
    hidden: Vec<String>,
}

impl Programs {
    fn new() -> Self {
        let (file, root) = (favor_config::players::file(), favor_config::favor_root());
        let (known, watcher) = (favor_config::players::read(&file), favor_config::Watcher::new(&root));
        let hidden = favor_config::Settings::load(&root).dock.player_hidden;
        Self { file, known, names: HashMap::new(), root, watcher, hidden }
    }

    /// Whether the settings changed what is shown.
    fn changed(&mut self) -> bool {
        if !self.watcher.changed() {
            return false;
        }
        let now = favor_config::Settings::load(&self.root).dock.player_hidden;
        let other = now != self.hidden;
        self.hidden = now;
        other
    }

    /// Those of `all` that may be shown. One that has something to play is remembered.
    fn shown(&mut self, all: Vec<(String, String)>, who: impl Fn(&str) -> Known) -> Vec<(String, String)> {
        self.names.retain(|n, _| all.iter().any(|(a, _)| a == n));
        let mut new = false;
        let shown = all
            .into_iter()
            .filter(|(name, status)| {
                if status != "Playing" && status != "Paused" {
                    return false;
                }
                let of = self.names.entry(name.clone()).or_insert_with(|| who(name));
                new |= favor_config::players::add(&mut self.known, of.clone());
                !favor_config::players::is_hidden(&self.hidden, &of.name)
            })
            .collect();
        if new {
            let _ = favor_config::players::write(&self.file, &self.known);
        }
        shown
    }
}

/// Which of the programs to show: the one that plays; among several the one shown before; else a
/// paused one, first the one shown before.
fn choose<'a>(all: &'a [(String, String)], before: &str) -> Option<&'a str> {
    let of = |status: &str| {
        let mut with = all.iter().filter(|(_, s)| s == status).map(|(n, _)| n.as_str());
        let first = with.clone().next();
        with.find(|n| *n == before).or(first)
    };
    of("Playing").or_else(|| of("Paused"))
}

/// The process behind a name on the bus.
fn pid_of(conn: &Connection, name: &str) -> u32 {
    let reply = conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(name,));
    reply.ok().and_then(|r| r.body().deserialize::<u32>().ok()).unwrap_or(0)
}

fn players(conn: &Connection) -> Vec<(String, Props)> {
    let Ok(bus) = zbus::blocking::fdo::DBusProxy::new(conn) else { return Vec::new() };
    let mut out = Vec::new();
    for name in bus.list_names().unwrap_or_default() {
        // playerctld only repeats another player.
        if !name.as_str().starts_with(PREFIX) || name.as_str().ends_with(".playerctld") {
            continue;
        }
        let reply = conn.call_method(Some(name.as_str()), PATH, Some("org.freedesktop.DBus.Properties"), "GetAll", &(PLAYER,));
        if let Some(p) = reply.ok().and_then(|r| r.body().deserialize::<Props>().ok()) {
            out.push((name.to_string(), p));
        }
    }
    out
}

/// What the program plays, and where its picture is.
fn read(name: &str, p: &Props) -> (Playing, String) {
    let meta: Props = p.get("Metadata").and_then(|m| Props::try_from(m.try_clone().ok()?).ok()).unwrap_or_default();
    let artist = meta.get("xesam:artist").and_then(|v| <Vec<String>>::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
    let mut title = short(&text(&meta, "xesam:title"));
    if title.is_empty() {
        // Nothing is said about what plays: the name of the program.
        let program = name.strip_prefix(PREFIX).unwrap_or(name).split('.').next().unwrap_or_default();
        title = program.chars().take(1).flat_map(char::to_uppercase).chain(program.chars().skip(1)).collect();
    }
    let playing = Playing {
        name: name.to_string(),
        title,
        artist: short(&artist.join(", ")),
        art: String::new(),
        playing: text(p, "PlaybackStatus") == "Playing",
        can_next: flag(p, "CanGoNext"),
        can_previous: flag(p, "CanGoPrevious"),
        // The bus counts in microseconds.
        position: number(p, "Position").max(0) / 1000,
        at: now_ms(),
        length: number(&meta, "mpris:length").max(0) / 1000,
        can_seek: flag(p, "CanSeek"),
        ..Playing::default()
    };
    (playing, text(&meta, "mpris:artUrl"))
}

fn write(path: &Path, p: &Playing) {
    let tmp = path.with_extension("json.tmp");
    if serde_json::to_string(p).is_ok_and(|json| std::fs::write(&tmp, json).is_ok()) {
        let _ = std::fs::rename(tmp, path);
    }
}

/// A player that starts at full volume although it was left lower gets the lower one back: Spotify
/// forgets its own slider. A player that keeps its volume is never touched.
#[derive(Default)]
struct Volumes {
    file: PathBuf,
    /// Last volume of a program, by its name without the number of its window.
    kept: BTreeMap<String, f64>,
    running: HashMap<String, Run>,
}

struct Run {
    since: Instant,
    given: u8,
}

/// So long after its start a player may still jump to full by itself.
const STARTING: Duration = Duration::from_secs(12);
const FULL: f64 = 0.995;

impl Volumes {
    fn load(file: PathBuf) -> Self {
        let kept = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Self { file, kept, running: HashMap::new() }
    }

    fn program(name: &str) -> String {
        name.strip_prefix(PREFIX).unwrap_or(name).split('.').take_while(|p| !p.starts_with("instance")).collect::<Vec<_>>().join(".")
    }

    /// The volume to give to the player `name`, which has `volume` now.
    fn seen(&mut self, name: &str, volume: f64, now: Instant) -> Option<f64> {
        let program = Self::program(name);
        let run = self.running.entry(name.to_string()).or_insert(Run { since: now, given: 0 });
        let kept = self.kept.get(&program).copied();
        if volume >= FULL && now.duration_since(run.since) < STARTING && run.given < 2 {
            let lower = kept.filter(|k| *k < FULL);
            run.given += u8::from(lower.is_some());
            return lower;
        }
        // Silence is a pause of a kind, not the volume to begin with next time.
        if (0.01..=1.5).contains(&volume) && kept.is_none_or(|k| (k - volume).abs() > 0.004) {
            self.kept.insert(program, volume);
            self.save();
        }
        None
    }

    fn save(&self) {
        let Some(dir) = self.file.parent().filter(|d| !d.as_os_str().is_empty()) else { return };
        let tmp = self.file.with_extension("tmp");
        let written = std::fs::create_dir_all(dir).is_ok() && serde_json::to_string(&self.kept).is_ok_and(|t| std::fs::write(&tmp, t).is_ok());
        if written {
            let _ = std::fs::rename(tmp, &self.file);
        }
    }

    /// Looks at every player; true while one of them is still starting.
    fn look(&mut self, conn: &Connection, all: &[(String, Props)]) -> bool {
        let now = Instant::now();
        self.running.retain(|n, _| all.iter().any(|(a, _)| a == n));
        for (name, p) in all {
            let Some(volume) = p.get("Volume").and_then(|v| f64::try_from(v).ok()) else { continue };
            if let Some(v) = self.seen(name, volume, now) {
                let _ = conn.call_method(
                    Some(name.as_str()),
                    PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &(PLAYER, "Volume", zbus::zvariant::Value::from(v)),
                );
            }
        }
        self.running.values().any(|r| now.duration_since(r.since) < STARTING)
    }
}

/// Follows the players of the session (blocking: a thread of its own).
pub fn follow(dir: &Path) {
    let file = dir.join("player.json");
    let mut last = Playing::default();
    write(&file, &last);
    // A connection of its own: a player that hangs holds up nothing else, and not for long.
    let Ok(conn) = zbus::blocking::connection::Builder::session().and_then(|b| b.method_timeout(Duration::from_secs(2)).build()) else {
        return;
    };
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rules = [
        zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).path(PATH).map(|b| b.build()),
        zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus")
            .and_then(|b| b.member("NameOwnerChanged"))
            .and_then(|b| b.arg0ns("org.mpris.MediaPlayer2"))
            .map(|b| b.build()),
    ];
    for rule in rules.into_iter().flatten() {
        let (conn, tx) = (conn.clone(), tx.clone());
        std::thread::spawn(move || {
            let Ok(signals) = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(64)) else { return };
            for _ in signals.flatten() {
                if tx.send(()).is_err() {
                    return;
                }
            }
        });
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))
        .unwrap_or_default();
    let mut volumes = Volumes::load(state.join("favoros/player-volumes.json"));
    let mut programs = Programs::new();
    let mut art_of = String::new();
    // Covers loaded from the net: which one, and whether it came.
    let (loaded_tx, loaded) = std::sync::mpsc::channel::<(String, PathBuf, bool)>();
    let (mut turn, mut turn_net) = (0u32, 0u32);
    // Another file each time: the dock sees that the picture is new.
    let mut small = |from: &Path| {
        turn += 1;
        let to = dir.join("icons").join(format!("player-{}.png", turn % 2));
        let cover = dir.join("icons").join(format!("cover-{}.png", turn % 2));
        let name = |p: &Path| p.to_string_lossy().into_owned();
        small_art(from, &to, &cover).map(|tint| (name(&to), name(&cover), tint)).unwrap_or_default()
    };
    loop {
        let all = players(&conn);
        let starting = volumes.look(&conn, &all);
        let states: Vec<(String, String)> = all.iter().map(|(n, p)| (n.clone(), text(p, "PlaybackStatus"))).collect();
        let states = programs.shown(states, |name| who(&conn, name));
        let now = choose(&states, &last.name).and_then(|name| all.iter().find(|(n, _)| n == name)).map(|(n, p)| read(n, p));
        let now = match now {
            Some((mut p, url)) => {
                if url == art_of {
                    (p.art, p.cover, p.tint) = (last.art.clone(), last.cover.clone(), last.tint);
                    for (of, file, came) in loaded.try_iter() {
                        if of == url {
                            (p.art, p.cover, p.tint) = if came { small(&file) } else { Default::default() };
                        }
                        let _ = std::fs::remove_file(file);
                    }
                } else if url.starts_with("https://") {
                    // The cover before stays until this one is here, unless it is another program's.
                    (p.art, p.cover, p.tint) = if last.name == p.name { (last.art.clone(), last.cover.clone(), last.tint) } else { Default::default() };
                    turn_net += 1;
                    let (of, file) = (url.clone(), dir.join(format!("cover-{turn_net}.part")));
                    let (done, wake) = (loaded_tx.clone(), tx.clone());
                    std::thread::spawn(move || {
                        let came = fetch(&of, &file).is_some();
                        let _ = done.send((of, file, came));
                        let _ = wake.send(());
                    });
                    art_of = url;
                } else {
                    (p.art, p.cover, p.tint) = art_file(&url).map(|from| small(&from)).unwrap_or_default();
                    art_of = url;
                }
                p.settle(&last);
                p.pid = if p.name == last.name && last.pid != 0 { last.pid } else { pid_of(&conn, &p.name) };
                p
            }
            None => {
                art_of.clear();
                Playing::default()
            }
        };
        if now != last {
            write(&file, &now);
            last = now;
        }
        // Until something changes. One that says nothing about a change is asked now and then.
        let wait = if starting {
            Duration::from_secs(1)
        } else if last.name.is_empty() { Duration::from_secs(60) } else { Duration::from_secs(5) };
        // With a program there a change in the settings is seen at once too.
        let until = Instant::now() + wait;
        let news = loop {
            let left = until.saturating_duration_since(Instant::now());
            let step = if programs.names.is_empty() { left } else { left.min(Duration::from_secs(1)) };
            match rx.recv_timeout(step) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if step < left && !programs.changed() => {}
                news => break news,
            }
        };
        match news {
            Ok(()) => {
                // A new track comes in several pieces.
                std::thread::sleep(Duration::from_millis(120));
                while rx.try_recv().is_ok() {}
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
        }
    }
}

/// A button of the player in the dock.
pub fn command(conn: &Connection, name: &str, what: &str) -> bool {
    if !name.starts_with(PREFIX) {
        return false;
    }
    // To a place in the song, in milliseconds. The bus asks for the song it is meant for.
    if let Some(to) = what.strip_prefix("seek:").and_then(|t| t.parse::<i64>().ok()) {
        let reply = conn.call_method(Some(name), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(PLAYER, "Metadata"));
        let meta = reply.ok().and_then(|r| r.body().deserialize::<OwnedValue>().ok()).and_then(|v| Props::try_from(v).ok()).unwrap_or_default();
        let track = meta.get("mpris:trackid").and_then(|v| {
            // Some programs give the path as a text.
            v.downcast_ref::<zbus::zvariant::ObjectPath>().map(|p| p.to_string()).ok().or_else(|| v.downcast_ref::<String>().ok())
        });
        let Some(track) = track.and_then(|t| zbus::zvariant::OwnedObjectPath::try_from(t).ok()) else { return false };
        return conn.call_method(Some(name), PATH, Some(PLAYER), "SetPosition", &(track, to.max(0).saturating_mul(1000))).is_ok();
    }
    let (interface, method) = match what {
        "toggle" => (PLAYER, "PlayPause"),
        "next" => (PLAYER, "Next"),
        "previous" => (PLAYER, "Previous"),
        "raise" => ("org.mpris.MediaPlayer2", "Raise"),
        _ => return false,
    };
    conn.call_method(Some(name), PATH, Some(interface), method, &()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn props(v: Vec<(&str, Value<'static>)>) -> Props {
        v.into_iter().map(|(k, v)| (k.to_string(), OwnedValue::try_from(v).unwrap())).collect()
    }

    #[test]
    fn the_one_that_plays_is_shown() {
        let all = |v: &[(&str, &str)]| v.iter().map(|(n, s)| (n.to_string(), s.to_string())).collect::<Vec<_>>();
        assert_eq!(choose(&all(&[("a", "Paused"), ("b", "Playing")]), "a"), Some("b"));
        assert_eq!(choose(&all(&[("a", "Playing"), ("b", "Playing")]), "b"), Some("b"));
        assert_eq!(choose(&all(&[("a", "Paused"), ("b", "Paused")]), "b"), Some("b"));
        assert_eq!(choose(&all(&[("a", "Stopped"), ("b", "Paused")]), "a"), Some("b"));
        assert_eq!(choose(&all(&[("a", "Stopped")]), "a"), None);
    }

    #[test]
    fn a_program_taken_out_is_not_shown() {
        let dir = std::env::temp_dir().join(format!("favor-players-{}", std::process::id()));
        let root = dir.join("root");
        let mut p = Programs {
            file: dir.join("players.json"),
            known: Vec::new(),
            names: HashMap::new(),
            watcher: favor_config::Watcher::new(&root),
            root: root.clone(),
            hidden: Vec::new(),
        };
        let who = |n: &str| match n {
            "org.mpris.MediaPlayer2.firefox.instance_1_9" => named(n, "Mozilla Firefox", "firefox.desktop"),
            _ => named(n, "", ""),
        };
        let all = || {
            [("firefox.instance_1_9", "Playing"), ("spotify", "Paused"), ("vlc", "Stopped")]
                .map(|(n, s)| (format!("{PREFIX}{n}"), s.to_string()))
                .to_vec()
        };
        assert_eq!(p.shown(all(), who).len(), 2);
        let known = favor_config::players::read(&dir.join("players.json"));
        assert_eq!(known.iter().map(|k| (k.name.as_str(), k.desktop.as_str())).collect::<Vec<_>>(), [("Mozilla Firefox", "firefox"), ("spotify", "")]);
        assert!(!p.changed());
        let mut s = favor_config::Settings::default();
        s.dock.player_hidden = vec!["Mozilla Firefox".into()];
        s.save(&root).unwrap();
        assert!(p.changed() && !p.changed());
        let shown = p.shown(all(), who);
        assert_eq!(choose(&shown, ""), Some("org.mpris.MediaPlayer2.spotify"), "the paused one, not the browser that plays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_plays_is_read() {
        let meta: HashMap<String, Value> = HashMap::from([
            ("xesam:title".to_string(), Value::from("  A\nsong ")),
            ("xesam:artist".to_string(), Value::from(vec!["One", "Two"])),
            ("mpris:artUrl".to_string(), Value::from("file:///tmp/a%20b.png")),
        ]);
        let p = props(vec![("PlaybackStatus", Value::from("Playing")), ("CanGoNext", Value::from(true)), ("Metadata", Value::from(meta))]);
        let (now, url) = read("org.mpris.MediaPlayer2.vlc", &p);
        assert_eq!((now.title.as_str(), now.artist.as_str()), ("A song", "One, Two"));
        assert!(now.playing && now.can_next && !now.can_previous);
        assert_eq!(art_file(&url), Some(PathBuf::from("/tmp/a b.png")));
        assert_eq!(art_file("https://example.org/a.png"), None);
        // A cover on the net is asked for safely, and nothing but one.
        let to = Path::new("/run/user/1000/favor-tray/cover-1.part");
        let c = fetch_config("https://i.scdn.co/image/ab67", to).unwrap();
        assert!(c.starts_with("url = \"https://i.scdn.co/image/ab67\"\n") && c.contains("proto-redir = \"=https\""));
        for bad in ["http://a.org/a.png", "file:///etc/passwd", "https://a.org/\"\noutput = \"/tmp/x", ""] {
            assert_eq!(fetch_config(bad, to), None, "{bad}");
        }
        // One that says nothing is called by its name.
        assert_eq!(read("org.mpris.MediaPlayer2.firefox.instance1", &props(vec![])).0.title, "Firefox");
    }

    #[test]
    fn a_song_that_goes_on_is_no_news() {
        let song = |position, at, playing| Playing { name: "a".into(), title: "b".into(), playing, position, at, length: 200_000, ..Playing::default() };
        let told = song(10_000, 1_000_000, true);
        let mut later = song(15_200, 1_005_000, true);
        later.settle(&told);
        assert_eq!(later, told);
        // Moved by the person, or stopped: news.
        for mut now in [song(60_000, 1_005_000, true), song(15_000, 1_005_000, false)] {
            now.settle(&told);
            assert_eq!(now.at, 1_005_000);
        }
    }

    #[test]
    fn a_player_that_forgets_its_volume_gets_it_back() {
        let dir = std::env::temp_dir().join(format!("favor-volumes-{}", std::process::id()));
        let file = dir.join("state/player-volumes.json");
        let (t, s) = (Instant::now(), Duration::from_secs);
        let spotify = "org.mpris.MediaPlayer2.spotify";
        let mut v = Volumes::load(file.clone());
        // Never seen before: its own volume stays, full is not taken for a choice at once.
        assert_eq!(v.seen(spotify, 1.0, t), None);
        assert_eq!(v.seen(spotify, 0.4, t + s(60)), None);
        assert_eq!(v.seen(spotify, 0.0, t + s(70)), None);
        // Started again, after a restart of the computer too.
        let mut v = Volumes::load(file.clone());
        assert_eq!(v.seen(spotify, 1.0, t), Some(0.4));
        assert_eq!(v.seen(spotify, 0.4, t + s(1)), None);
        assert_eq!(v.seen(spotify, 1.0, t + s(5)), Some(0.4), "full again once it has signed in");
        // The person wants it full: not disputed for ever, and remembered later.
        assert_eq!(v.seen(spotify, 1.0, t + s(6)), None);
        let mut v = Volumes::load(file.clone());
        assert_eq!(v.seen(spotify, 1.0, t + s(30)), None);
        // One that keeps its volume itself is left alone, and windows of one program share it.
        assert_eq!(v.seen("org.mpris.MediaPlayer2.mpv.instance12", 0.7, t), None);
        assert_eq!(v.seen("org.mpris.MediaPlayer2.mpv.instance13", 0.6, t), None);
        assert_eq!(v.kept["mpv"], 0.6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn covers_are_made_small() {
        let dir = std::env::temp_dir().join(format!("favor-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to, large) = (dir.join("cover.png"), dir.join("small.png"), dir.join("large.png"));
        image::RgbaImage::from_pixel(640, 360, image::Rgba([200, 30, 30, 255])).save(&from).unwrap();
        assert_eq!(small_art(&from, &to, &large), Some(0xC81E1E));
        assert_eq!(image::open(&to).unwrap().to_rgba8().dimensions(), (ART, ART));
        assert_eq!(image::open(&large).unwrap().to_rgba8().dimensions(), (COVER, COVER));
        assert_eq!(tint_of(&image::RgbaImage::from_pixel(9, 9, image::Rgba([90, 90, 90, 255]))), 0);
        std::fs::write(&from, "not a picture").unwrap();
        assert!(small_art(&from, &to, &large).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
