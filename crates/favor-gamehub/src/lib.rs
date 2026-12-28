//! FavorOS Games: one list of the games this computer has. Nothing is kept that the system does not
//! know: Steam games come from Steam's own manifests, the others from the menu entries (`.desktop`
//! files with the category Game) that the Store, favor-win, favor-droid and packages write.
//! A game starts from an argument list, never through a shell.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Steam,
    Windows,
    Linux,
    Android,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Steam => "Steam",
            Source::Windows => "Windows",
            Source::Linux => "Linux",
            Source::Android => "Android",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    /// Steam: `steam:<appid>`; others: the menu entry's file name.
    pub id: String,
    pub title: String,
    pub source: Source,
    /// Steam's own record of the last start, seconds since 1970 (0 = never or unknown).
    pub last_played: i64,
    /// `Icon=` of the menu entry: a file or a name in the icon themes; empty for Steam.
    pub icon: String,
    /// What to run: a menu entry's `Exec=` line, or the Steam address.
    pub exec: String,
    pub terminal: bool,
}

// ---------------------------------------------------------------- Steam

/// Folders that hold Steam games: Steam's own and those in `libraryfolders.vdf`.
pub fn steam_library_dirs(home: &Path) -> Vec<PathBuf> {
    let roots = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |p: PathBuf, out: &mut Vec<PathBuf>| {
        let key = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if p.is_dir() && seen.insert(key) {
            out.push(p);
        }
    };
    for root in roots {
        let apps = root.join("steamapps");
        add(apps.clone(), &mut out);
        if let Ok(text) = fs::read_to_string(apps.join("libraryfolders.vdf")) {
            for line in text.lines() {
                if let Some(("path", v)) = vdf_pair(line) {
                    add(PathBuf::from(v).join("steamapps"), &mut out);
                }
            }
        }
    }
    out
}

/// `"key"  "value"` of Valve's text format, with `\\` and `\"` undone.
fn vdf_pair(line: &str) -> Option<(&str, String)> {
    let line = line.trim();
    let rest = line.strip_prefix('"')?;
    let (key, rest) = rest.split_once('"')?;
    let rest = rest.trim_start().strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some((key, value)),
            '\\' => match chars.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(o) => value.push(o),
                None => return None,
            },
            c => value.push(c),
        }
    }
    None
}

/// Steam's programs that are not games.
fn steam_tool(appid: &str, name: &str) -> bool {
    appid == "228980"
        || name.starts_with("Proton")
        || name.starts_with("Steam Linux Runtime")
        || name.starts_with("Steamworks Common")
        || name.starts_with("Steam Controller Configs")
}

pub fn parse_steam_manifest(text: &str) -> Option<Game> {
    let (mut appid, mut name, mut last, mut state) = (String::new(), String::new(), 0i64, 0u32);
    for line in text.lines() {
        let Some((k, v)) = vdf_pair(line) else { continue };
        match k {
            "appid" => appid = v,
            "name" => name = v,
            "LastPlayed" => last = v.parse().unwrap_or(0),
            "StateFlags" => state = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    // Bit 4: fully installed. A download in progress or an update half-way is not a game to start.
    if appid.is_empty() || !appid.bytes().all(|b| b.is_ascii_digit()) || name.trim().is_empty() || state & 4 == 0 || steam_tool(&appid, &name) {
        return None;
    }
    Some(Game { id: format!("steam:{appid}"), title: name, source: Source::Steam, last_played: last.max(0), icon: String::new(), exec: format!("steam://rungameid/{appid}"), terminal: false })
}

pub fn scan_steam(home: &Path) -> Vec<Game> {
    let mut games = Vec::new();
    let mut seen = HashSet::new();
    for dir in steam_library_dirs(home) {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                continue;
            }
            // A manifest is a few hundred bytes; anything big is not one.
            if e.metadata().map(|m| m.len() > 256 * 1024).unwrap_or(true) {
                continue;
            }
            if let Some(g) = fs::read_to_string(e.path()).ok().and_then(|t| parse_steam_manifest(&t)) {
                if seen.insert(g.id.clone()) {
                    games.push(g);
                }
            }
        }
    }
    games
}

// ---------------------------------------------------------------- menu entries

/// A menu entry that is a game; `None` for everything else.
pub fn parse_game_entry(file_name: &str, text: &str, lang: &str) -> Option<Game> {
    let (mut in_main, mut kind, mut exec, mut icon, mut cats) = (false, String::new(), String::new(), String::new(), String::new());
    let (mut name, mut name_loc, mut hidden, mut terminal) = (String::new(), String::new(), false, false);
    let loc = format!("Name[{lang}]");
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Type" => kind = v.into(),
            "Name" => name = v.into(),
            "Exec" => exec = v.into(),
            "Icon" => icon = v.into(),
            "Categories" => cats = v.into(),
            "NoDisplay" | "Hidden" => hidden |= v.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
            _ if k == loc => name_loc = v.into(),
            _ => {}
        }
    }
    let cats: Vec<&str> = cats.split(';').map(str::trim).filter(|c| !c.is_empty()).collect();
    if kind != "Application" || hidden || exec.is_empty() || !cats.contains(&"Game") {
        return None;
    }
    // The stores' own clients are not games.
    let lower = file_name.to_ascii_lowercase();
    if ["steam.desktop", "com.valvesoftware.steam.desktop", "lutris.desktop", "net.lutris.lutris.desktop"].contains(&lower.as_str()) || exec.contains("steam://rungameid") {
        return None;
    }
    let first = exec.split_whitespace().next().unwrap_or("");
    let first = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or("");
    let source = if cats.contains(&"Android") || first == "favor-droid" {
        Source::Android
    } else if cats.contains(&"Windows") || first == "favor-win" {
        Source::Windows
    } else {
        Source::Linux
    };
    let title = [name_loc, name].into_iter().find(|n| !n.is_empty()).unwrap_or_else(|| file_name.trim_end_matches(".desktop").to_string());
    Some(Game { id: file_name.to_string(), title, source, last_played: 0, icon, exec, terminal })
}

pub fn scan_entries(dirs: &[PathBuf], lang: &str) -> Vec<Game> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        let mut files: Vec<_> = rd.flatten().collect();
        files.sort_by_key(|e| e.file_name());
        for e in files {
            let name = e.file_name().to_string_lossy().into_owned();
            // The first folder in the list wins, as in the menu.
            if !name.ends_with(".desktop") || !seen.insert(name.clone()) {
                continue;
            }
            if e.metadata().map(|m| m.len() > 64 * 1024).unwrap_or(true) {
                continue;
            }
            if let Some(g) = fs::read_to_string(e.path()).ok().and_then(|t| parse_game_entry(&name, &t, lang)) {
                out.push(g);
            }
        }
    }
    out
}

/// Every game, favourites first, then by title.
pub fn scan_all(home: &Path, dirs: &[PathBuf], lang: &str, record: &PlayRecord) -> Vec<Game> {
    let mut games = scan_steam(home);
    games.extend(scan_entries(dirs, lang));
    for g in &mut games {
        g.last_played = g.last_played.max(record.last_played(&g.id));
    }
    games.sort_by(|a, b| record.is_favorite(&b.id).cmp(&record.is_favorite(&a.id)).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())));
    games
}

pub fn filter<'a>(games: &'a [Game], source: Option<Source>, query: &str) -> Vec<&'a Game> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    games.iter().filter(|g| source.is_none_or(|s| g.source == s)).filter(|g| words.iter().all(|w| g.title.to_lowercase().contains(w.as_str()))).collect()
}


// ---------------------------------------------------------------- pictures

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtKind {
    /// A tall cover: fills the tile.
    Cover,
    /// A wide header or an icon: shown whole.
    Picture,
}

fn steam_roots(home: &Path) -> [PathBuf; 3] {
    [home.join(".local/share/Steam"), home.join(".steam/steam"), home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")]
}

/// The cover Steam keeps for a game (old and new layout of `appcache/librarycache`), else its header or icon.
pub fn steam_art(home: &Path, appid: &str) -> Option<(PathBuf, ArtKind)> {
    if appid.is_empty() || !appid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    for root in steam_roots(home) {
        let cache = root.join("appcache/librarycache");
        let sub = cache.join(appid);
        // New layout: one folder per game, files in it or in a folder named by a hash.
        let mut folders = vec![sub.clone()];
        if let Ok(rd) = fs::read_dir(&sub) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            v.sort();
            folders.extend(v);
        }
        for (name, kind) in [("library_600x900.jpg", ArtKind::Cover), ("header.jpg", ArtKind::Picture), ("library_header.jpg", ArtKind::Picture), ("logo.png", ArtKind::Picture)] {
            for f in &folders {
                let p = f.join(name);
                if p.is_file() {
                    return Some((p, kind));
                }
            }
            // Old layout: files named by the id.
            let old = cache.join(format!("{appid}_{}", name.replace("library_600x900", "library_600x900").replace("library_header", "header")));
            if old.is_file() {
                return Some((old, kind));
            }
        }
        let icon = cache.join(format!("{appid}_icon.jpg"));
        if icon.is_file() {
            return Some((icon, ArtKind::Picture));
        }
    }
    None
}

/// An icon by name in the icon themes, as the menu looks for it; a path stays a path.
pub fn find_icon(name: &str, home: &Path) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return Path::new(name).is_file().then(|| PathBuf::from(name));
    }
    if name.contains('/') || name.contains("..") {
        return None;
    }
    let bases = [
        home.join(".local/share/icons"),
        home.join(".local/share/flatpak/exports/share/icons"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
        PathBuf::from("/usr/local/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    let sizes = ["512x512", "256x256", "scalable", "128x128", "192x192", "96x96", "64x64", "48x48"];
    for base in &bases {
        let mut themes = vec![base.join("hicolor")];
        if let Ok(rd) = fs::read_dir(base) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !themes.contains(p)).collect();
            v.sort();
            themes.extend(v);
        }
        for theme in themes {
            for size in sizes {
                for ext in ["png", "svg"] {
                    let p = theme.join(size).join("apps").join(format!("{name}.{ext}"));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        // Programs of the system and Store put their icons straight in a folder.
        for ext in ["png", "svg"] {
            let p = base.join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["png", "svg"].iter().map(|e| PathBuf::from("/usr/share/pixmaps").join(format!("{name}.{e}"))).find(|p| p.is_file())
}

/// The picture for a game: Steam's cover first, then the entry's icon.
pub fn art_for(game: &Game, home: &Path) -> Option<(PathBuf, ArtKind)> {
    if game.source == Source::Steam {
        let appid = game.id.strip_prefix("steam:")?;
        if let Some(a) = steam_art(home, appid) {
            return Some(a);
        }
        return find_icon(&format!("steam_icon_{appid}"), home).map(|p| (p, ArtKind::Picture));
    }
    find_icon(&game.icon, home).map(|p| (p, ArtKind::Picture))
}

pub struct Art {
    pub kind: ArtKind,
    pub premultiplied: bool,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes a picture no larger than 4 MiB of file and about 80 megapixels, scaled to fit `max` pixels.
/// SVG icons are drawn with resvg (shapes only, no fonts needed).
pub fn load_art(path: &Path, kind: ArtKind, max: (u32, u32)) -> Option<Art> {
    if fs::metadata(path).ok()?.len() > 4 << 20 {
        return None;
    }
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        let data = fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let (sw, sh) = (tree.size().width(), tree.size().height());
        if !(sw > 0.0 && sh > 0.0) {
            return None;
        }
        let k = (max.0 as f32 / sw).min(max.1 as f32 / sh);
        let (w, h) = (((sw * k).round() as u32).max(1), ((sh * k).round() as u32).max(1));
        let mut pm = resvg::tiny_skia::Pixmap::new(w, h)?;
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pm.as_mut());
        return Some(Art { kind, premultiplied: true, width: w, height: h, rgba: pm.take() });
    }
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || (w as u64) * (h as u64) > 80_000_000 {
        return None;
    }
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let img = if w > max.0 || h > max.1 { img.resize(max.0, max.1, image::imageops::FilterType::Triangle) } else { img };
    let rgba = img.to_rgba8();
    Some(Art { kind, premultiplied: false, width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

// ---------------------------------------------------------------- what the person did here

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayRecord {
    #[serde(default)]
    last: BTreeMap<String, i64>,
    #[serde(default)]
    favorites: Vec<String>,
}

impl PlayRecord {
    pub fn default_path() -> PathBuf {
        favor_config::user_data_dir().join("favor-gamehub").join("games.toml")
    }

    /// A file that cannot be read is an error to show, not a reason to start empty and later overwrite it.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(t) => toml::from_str(&t).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        favor_calendar::write_private_atomic(path, text.as_bytes())
    }

    pub fn last_played(&self, id: &str) -> i64 {
        self.last.get(id).copied().unwrap_or(0)
    }

    pub fn started(&mut self, id: &str, now: i64) {
        self.last.insert(id.to_string(), now);
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.iter().any(|f| f == id)
    }

    pub fn toggle_favorite(&mut self, id: &str) {
        match self.favorites.iter().position(|f| f == id) {
            Some(i) => {
                self.favorites.remove(i);
            }
            None => self.favorites.push(id.to_string()),
        }
    }
}

// ---------------------------------------------------------------- starting

/// The program and its arguments for a game, without a shell. `None` for an empty or broken `Exec=`.
pub fn launch_argv(game: &Game) -> Option<Vec<String>> {
    let (prog, args) = if game.source == Source::Steam {
        (steam_program(), vec![game.exec.clone()])
    } else {
        favor_fileops::apps::expand_exec_standalone(&game.exec)?
    };
    let mut argv = vec![prog];
    argv.extend(args);
    if game.terminal {
        let mut t = vec!["favor-terminal".to_string(), "-e".to_string()];
        t.extend(argv);
        argv = t;
    }
    Some(argv)
}

fn steam_program() -> String {
    "steam".to_string()
}

/// Starts the game as the desktop user on the chosen graphics card. The child is returned so the
/// caller can say when it closes at once.
pub fn start(game: &Game, gpu_choice: Option<&str>) -> Result<std::process::Child, String> {
    let argv = launch_argv(game).ok_or_else(|| "empty command".to_string())?;
    let env = favor_fileops::apps::gpu_env(&argv, &[game.id.as_str()], gpu_choice);
    let full = favor_fileops::apps::as_user_argv(&argv);
    std::process::Command::new(&full[0])
        .args(&full[1..])
        .envs(env)
        .current_dir(favor_config::user_home())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", full[0]))
}

/// "5 min ago", "3 days ago" … for the list.
pub fn ago_words(now: i64, then: i64) -> Option<(u8, i64)> {
    if then <= 0 || then > now + 60 {
        return None;
    }
    let s = now - then;
    Some(match s {
        0..=89 => (0, 0),
        90..=3599 => (1, s / 60),
        3600..=86_399 => (2, s / 3600),
        86_400..=2_591_999 => (3, s / 86_400),
        _ => (4, s / 2_592_000),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACF: &str = "\"AppState\"\n{\n\t\"appid\"\t\t\"570\"\n\t\"name\"\t\t\"Dota \\\"2\\\"\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"LastPlayed\"\t\t\"1700000000\"\n}\n";

    #[test]
    fn steam_manifest_reads_and_skips_what_is_not_a_game() {
        let g = parse_steam_manifest(ACF).unwrap();
        assert_eq!((g.id.as_str(), g.title.as_str(), g.last_played), ("steam:570", "Dota \"2\"", 1_700_000_000));
        assert_eq!(g.exec, "steam://rungameid/570");
        assert!(parse_steam_manifest(&ACF.replace("\"4\"", "\"1026\"")).is_none(), "an update in progress");
        assert!(parse_steam_manifest(&ACF.replace("570", "228980")).is_none(), "redistributables");
        assert!(parse_steam_manifest(&ACF.replace("Dota", "Proton")).is_none());
        assert!(parse_steam_manifest(&ACF.replace("\"570\"", "\"5;rm\"")).is_none(), "not a number");
        assert!(parse_steam_manifest("garbage \"").is_none());
    }

    #[test]
    fn steam_libraries_follow_the_vdf() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let apps = home.path().join(".local/share/Steam/steamapps");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(other.path().join("steamapps")).unwrap();
        fs::write(apps.join("libraryfolders.vdf"), format!("\"libraryfolders\"\n{{\n \"0\"\n {{\n  \"path\"\t\t\"{}\"\n }}\n}}\n", other.path().display())).unwrap();
        fs::write(other.path().join("steamapps/appmanifest_570.acf"), ACF).unwrap();
        fs::write(apps.join("appmanifest_1.acf"), "broken").unwrap();
        let games = scan_steam(home.path());
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].title, "Dota \"2\"");
    }

    #[test]
    fn menu_entries_become_games_by_category() {
        let win = "[Desktop Entry]\nType=Application\nName=Witcher\nName[ru]=Ведьмак\nExec=favor-win launch /games/w.exe\nCategories=Game;Windows;\n";
        let g = parse_game_entry("favor-win-w.desktop", win, "ru").unwrap();
        assert_eq!((g.title.as_str(), g.source), ("Ведьмак", Source::Windows));
        let droid = "[Desktop Entry]\nType=Application\nName=Cats\nExec=favor-droid run com.cats\nCategories=Game;Android;\n";
        assert_eq!(parse_game_entry("a.desktop", droid, "en").unwrap().source, Source::Android);
        let native = "[Desktop Entry]\nType=Application\nName=SuperTux\nExec=supertux2\nCategories=Game;ArcadeGame;\n";
        assert_eq!(parse_game_entry("s.desktop", native, "en").unwrap().source, Source::Linux);
        assert!(parse_game_entry("x.desktop", "[Desktop Entry]\nType=Application\nName=Editor\nExec=ed\nCategories=Utility;\n", "en").is_none());
        assert!(parse_game_entry("x.desktop", &native.replace("Exec", "NoDisplay=true\nExec"), "en").is_none());
        assert!(parse_game_entry("steam.desktop", native, "en").is_none(), "the client is not a game");
        assert!(parse_game_entry("steam_app_1.desktop", &native.replace("supertux2", "steam steam://rungameid/1"), "en").is_none(), "Steam's own copies come from the manifests");
    }

    #[test]
    fn start_command_is_an_argument_list_not_a_shell_line() {
        let evil = Game { id: "e".into(), title: "e".into(), source: Source::Linux, last_played: 0, icon: String::new(), exec: "game --name \"a b; rm -rf ~\" %U".into(), terminal: false };
        let argv = launch_argv(&evil).unwrap();
        assert_eq!(argv, vec!["game", "--name", "a b; rm -rf ~"]);
        let steam = parse_steam_manifest(ACF).unwrap();
        assert_eq!(launch_argv(&steam).unwrap(), vec!["steam", "steam://rungameid/570"]);
        let term = Game { terminal: true, ..evil.clone() };
        assert_eq!(&launch_argv(&term).unwrap()[..2], &["favor-terminal", "-e"]);
        assert!(launch_argv(&Game { exec: "   ".into(), ..evil }).is_none());
    }

    #[test]
    fn record_keeps_favorites_and_never_replaces_a_broken_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("d/games.toml");
        assert_eq!(PlayRecord::load(&p).unwrap(), PlayRecord::default());
        let mut r = PlayRecord::default();
        r.started("a", 100);
        r.toggle_favorite("b");
        r.save(&p).unwrap();
        assert_eq!(PlayRecord::load(&p).unwrap(), r);
        r.toggle_favorite("b");
        assert!(!r.is_favorite("b"));
        fs::write(&p, "= not toml").unwrap();
        assert!(PlayRecord::load(&p).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "= not toml");
    }

    #[test]
    fn list_sorts_favorites_first_and_filters() {
        let g = |id: &str, t: &str, s| Game { id: id.into(), title: t.into(), source: s, last_played: 0, icon: String::new(), exec: "x".into(), terminal: false };
        let mut rec = PlayRecord::default();
        rec.toggle_favorite("z.desktop");
        let home = tempfile::tempdir().unwrap();
        let apps = tempfile::tempdir().unwrap();
        for (f, n) in [("a.desktop", "Beta"), ("z.desktop", "Zeta"), ("c.desktop", "alpha")] {
            fs::write(apps.path().join(f), format!("[Desktop Entry]\nType=Application\nName={n}\nExec=g\nCategories=Game;\n")).unwrap();
        }
        rec.started("c.desktop", 5);
        let all = scan_all(home.path(), &[apps.path().to_path_buf()], "en", &rec);
        assert_eq!(all.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), vec!["Zeta", "alpha", "Beta"]);
        assert_eq!(all[1].last_played, 5);
        let some = vec![g("1", "Half-Life 2", Source::Steam), g("2", "Half Moon", Source::Linux)];
        assert_eq!(filter(&some, None, "half life").len(), 1);
        assert_eq!(filter(&some, Some(Source::Linux), "").len(), 1);
    }

    #[test]
    fn ago_is_honest_about_unknown_and_future() {
        assert_eq!(ago_words(1000, 0), None);
        assert_eq!(ago_words(1000, 5000), None);
        assert_eq!(ago_words(100_000, 100_000 - 7200), Some((2, 2)));
    }

    #[test]
    fn pictures_are_found_in_both_steam_layouts_and_icon_themes() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join(".local/share/Steam/appcache/librarycache");
        fs::create_dir_all(cache.join("570/abc")).unwrap();
        fs::write(cache.join("570_header.jpg"), b"x").unwrap();
        assert_eq!(steam_art(home.path(), "570").unwrap().1, ArtKind::Picture);
        fs::write(cache.join("570/abc/library_600x900.jpg"), b"x").unwrap();
        assert_eq!(steam_art(home.path(), "570").unwrap().1, ArtKind::Cover, "the cover beats the header");
        assert!(steam_art(home.path(), "../x").is_none());
        assert!(steam_art(home.path(), "571").is_none());
        let icons = home.path().join(".local/share/icons/hicolor/256x256/apps");
        fs::create_dir_all(&icons).unwrap();
        fs::write(icons.join("supertux.png"), b"x").unwrap();
        assert!(find_icon("supertux", home.path()).is_some());
        assert!(find_icon("../../etc/passwd", home.path()).is_none());
        assert!(find_icon("", home.path()).is_none());
        assert!(find_icon("/nonexistent/x.png", home.path()).is_none());
    }

    #[test]
    fn art_decoding_survives_garbage_and_scales_down() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.jpg");
        fs::write(&bad, b"not an image").unwrap();
        assert!(load_art(&bad, ArtKind::Cover, (100, 100)).is_none());
        let good = dir.path().join("good.png");
        image::RgbaImage::from_pixel(400, 600, image::Rgba([10, 20, 30, 255])).save(&good).unwrap();
        let a = load_art(&good, ArtKind::Cover, (200, 300)).unwrap();
        assert_eq!((a.width, a.height), (200, 300));
        assert_eq!(a.rgba.len(), 200 * 300 * 4);
        assert!(load_art(&dir.path().join("none.png"), ArtKind::Cover, (10, 10)).is_none());
        let svg = dir.path().join("a.svg");
        fs::write(&svg, "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='20'><rect width='40' height='20' fill='red'/></svg>").unwrap();
        let s = load_art(&svg, ArtKind::Picture, (80, 80)).unwrap();
        assert_eq!((s.width, s.height, s.premultiplied), (80, 40, true));
        fs::write(&svg, "<svg").unwrap();
        assert!(load_art(&svg, ArtKind::Picture, (80, 80)).is_none());
    }
}
