//! Bookmarks of the browsers of that system.

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::find::{below, child, Source, System};
use crate::plist;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    Folder { title: String, inside: Vec<Mark> },
    /// `added` in microseconds since 1970, 0 when unknown.
    Link { title: String, url: String, added: i64 },
}

/// The bookmarks of one browser: its name, and the profile when it has several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browser {
    pub name: String,
    pub marks: Vec<Mark>,
}

pub fn count(marks: &[Mark]) -> usize {
    marks.iter().map(|m| if let Mark::Folder { inside, .. } = m { count(inside) } else { 1 }).sum()
}

/// Pages of the browser itself and files of that system lead nowhere here.
fn useful(url: &str) -> bool {
    let low = url.get(..12).unwrap_or(url).to_ascii_lowercase();
    ["http://", "https://", "ftp://", "javascript:", "mailto:"].iter().any(|p| low.starts_with(p))
}

/// (system, folder of its data in the home folder, name)
const CHROMIUM: &[(System, &str, &str)] = &[
    (System::Windows, "AppData/Local/Google/Chrome/User Data", "Chrome"),
    (System::Windows, "AppData/Local/Microsoft/Edge/User Data", "Edge"),
    (System::Windows, "AppData/Local/BraveSoftware/Brave-Browser/User Data", "Brave"),
    (System::Windows, "AppData/Local/Vivaldi/User Data", "Vivaldi"),
    (System::Windows, "AppData/Local/Yandex/YandexBrowser/User Data", "Yandex"),
    (System::Windows, "AppData/Local/Chromium/User Data", "Chromium"),
    (System::Windows, "AppData/Roaming/Opera Software/Opera Stable", "Opera"),
    (System::Windows, "AppData/Roaming/Opera Software/Opera GX Stable", "Opera GX"),
    (System::Mac, "Library/Application Support/Google/Chrome", "Chrome"),
    (System::Mac, "Library/Application Support/Microsoft Edge", "Edge"),
    (System::Mac, "Library/Application Support/BraveSoftware/Brave-Browser", "Brave"),
    (System::Mac, "Library/Application Support/Vivaldi", "Vivaldi"),
    (System::Mac, "Library/Application Support/Yandex/YandexBrowser", "Yandex"),
    (System::Mac, "Library/Application Support/Chromium", "Chromium"),
    (System::Mac, "Library/Application Support/Arc/User Data", "Arc"),
    (System::Mac, "Library/Application Support/com.operasoftware.Opera", "Opera"),
    (System::Mac, "Library/Application Support/com.operasoftware.OperaGX", "Opera GX"),
    (System::Linux, ".config/google-chrome", "Chrome"),
    (System::Linux, ".var/app/com.google.Chrome/config/google-chrome", "Chrome"),
    (System::Linux, ".config/microsoft-edge", "Edge"),
    (System::Linux, ".var/app/com.microsoft.Edge/config/microsoft-edge", "Edge"),
    (System::Linux, ".config/BraveSoftware/Brave-Browser", "Brave"),
    (System::Linux, ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser", "Brave"),
    (System::Linux, ".config/vivaldi", "Vivaldi"),
    (System::Linux, ".config/yandex-browser", "Yandex"),
    (System::Linux, ".config/favor-browser", "Favor Browser"),
    (System::Linux, ".config/chromium", "Chromium"),
    (System::Linux, "snap/chromium/common/chromium", "Chromium"),
    (System::Linux, ".var/app/org.chromium.Chromium/config/chromium", "Chromium"),
    (System::Linux, ".config/opera", "Opera"),
];

const FIREFOX: &[(System, &str)] = &[
    (System::Windows, "AppData/Roaming/Mozilla/Firefox/Profiles"),
    (System::Mac, "Library/Application Support/Firefox/Profiles"),
    (System::Linux, ".mozilla/firefox"),
    (System::Linux, ".config/mozilla/firefox"),
    (System::Linux, "snap/firefox/common/.mozilla/firefox"),
    (System::Linux, ".var/app/org.mozilla.firefox/.mozilla/firefox"),
];

/// All browsers with at least one bookmark. `temp`: a private folder on this disk.
pub fn read(src: &Source, temp: &Path) -> Vec<Browser> {
    let mut out = Vec::new();
    if src.system == System::Mac {
        let marks = below(&src.home, "Library/Safari/Bookmarks.plist").and_then(|f| fs::read(f).ok()).map(|t| safari(&t)).unwrap_or_default();
        push(&mut out, "Safari", Some(marks).filter(|m| count(m) > 0).into_iter().collect());
    }
    for (_, dir, name) in CHROMIUM.iter().filter(|(s, ..)| *s == src.system) {
        let Some(dir) = below(&src.home, dir) else { continue };
        // Opera keeps the profile in the folder itself, the others beside each other.
        let mut files: Vec<PathBuf> = child(&dir, "Bookmarks").into_iter().collect();
        let mut profiles: Vec<PathBuf> = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        profiles.sort();
        files.extend(profiles.iter().filter_map(|p| child(p, "Bookmarks")));
        let found = files.iter().filter_map(|f| fs::read(f).ok()).map(|t| chromium(&t)).filter(|m| count(m) > 0).collect();
        push(&mut out, name, found);
    }
    let mut dbs: Vec<PathBuf> = FIREFOX
        .iter()
        .filter(|(s, _)| *s == src.system)
        .filter_map(|(_, dir)| fs::read_dir(below(&src.home, dir)?).ok())
        .flatten()
        .flatten()
        .filter_map(|e| child(&e.path(), "places.sqlite"))
        .collect();
    dbs.sort();
    push(&mut out, "Firefox", dbs.iter().filter_map(|d| firefox(d, temp).ok()).filter(|m| count(m) > 0).collect());
    out
}

/// The file "Bookmarks.plist" of Safari.
pub fn safari(data: &[u8]) -> Vec<Mark> {
    fn walk(v: &plist::Value) -> Option<Mark> {
        if let Some(url) = v.get("URLString").and_then(|u| u.text()) {
            let title = v.get("URIDictionary").and_then(|d| d.get("title")).and_then(|t| t.text()).unwrap_or(url).to_string();
            return useful(url).then(|| Mark::Link { title, url: url.into(), added: 0 });
        }
        let inside: Vec<Mark> = v.get("Children")?.list().iter().filter_map(walk).collect();
        let title = match v.get("Title").and_then(|t| t.text()).unwrap_or("") {
            "com.apple.ReadingList" => "Reading List",
            "BookmarksMenu" => "Menu",
            t => t,
        };
        (!inside.is_empty()).then(|| Mark::Folder { title: title.into(), inside })
    }
    let Some(Mark::Folder { inside, .. }) = plist::read(data).as_ref().and_then(walk) else { return vec![] };
    // The bar comes first and by itself, as from the other browsers.
    let mut out = Vec::new();
    let mut rest = Vec::new();
    for m in inside {
        match m {
            Mark::Folder { title, inside } if title == "BookmarksBar" => out.extend(inside),
            m => rest.push(m),
        }
    }
    out.extend(rest);
    out
}

fn push(out: &mut Vec<Browser>, name: &str, found: Vec<Vec<Mark>>) {
    let before = out.iter().filter(|b| b.name == name || b.name.strip_prefix(name).is_some_and(|r| r.trim_start().parse::<u32>().is_ok())).count();
    for (n, marks) in found.into_iter().enumerate() {
        out.push(Browser { name: if before + n == 0 { name.into() } else { format!("{name} {}", before + n + 1) }, marks });
    }
}

/// The file "Bookmarks" of Chrome and its relatives.
pub fn chromium(text: &[u8]) -> Vec<Mark> {
    let Ok(v) = serde_json::from_slice::<Value>(text) else { return vec![] };
    let list = |v: &Value| v["children"].as_array().into_iter().flatten().filter_map(node).collect::<Vec<_>>();
    let roots = &v["roots"];
    let mut out = list(&roots["bookmark_bar"]);
    for other in ["other", "synced"] {
        let inside = list(&roots[other]);
        if !inside.is_empty() {
            out.push(Mark::Folder { title: roots[other]["name"].as_str().unwrap_or(other).into(), inside });
        }
    }
    out
}

fn node(v: &Value) -> Option<Mark> {
    let title = v["name"].as_str().unwrap_or("").to_string();
    if let Some(url) = v["url"].as_str() {
        // Microseconds since 1601.
        let added = v["date_added"].as_str().and_then(|t| t.parse::<i64>().ok()).map_or(0, |t| (t - 11_644_473_600_000_000).max(0));
        return useful(url).then(|| Mark::Link { title, url: url.into(), added });
    }
    let inside: Vec<Mark> = v["children"].as_array()?.iter().filter_map(node).collect();
    (!inside.is_empty()).then_some(Mark::Folder { title, inside })
}

/// Bookmarks of a Firefox on that system. SQLite writes beside a database even to read it, so
/// it works on a copy.
fn firefox(db: &Path, temp: &Path) -> Result<Vec<Mark>, Box<dyn std::error::Error>> {
    let dir = Private::new(temp)?;
    let copy = dir.0.join("places.sqlite");
    fs::copy(db, &copy)?;
    let wal = db.with_file_name("places.sqlite-wal");
    if wal.exists() {
        fs::copy(wal, dir.0.join("places.sqlite-wal"))?;
    }
    let c = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let mut out = level(&c, root(&c, "toolbar_____")?, 0)?;
    for (guid, title) in [("menu________", "Menu"), ("unfiled_____", "Other"), ("mobile______", "Mobile")] {
        let inside = root(&c, guid).and_then(|id| level(&c, id, 0)).unwrap_or_default();
        if !inside.is_empty() {
            out.push(Mark::Folder { title: title.into(), inside });
        }
    }
    Ok(out)
}

fn root(c: &Connection, guid: &str) -> rusqlite::Result<i64> {
    c.query_row("SELECT id FROM moz_bookmarks WHERE guid = ?1", [guid], |r| r.get(0))
}

fn level(c: &Connection, parent: i64, depth: u32) -> rusqlite::Result<Vec<Mark>> {
    // A damaged database may have a folder inside itself.
    if depth > 60 {
        return Ok(vec![]);
    }
    let mut q = c.prepare_cached(
        "SELECT b.id, b.type, IFNULL(b.title, ''), h.url, IFNULL(b.dateAdded, 0) FROM moz_bookmarks b \
         LEFT JOIN moz_places h ON h.id = b.fk WHERE b.parent = ?1 AND b.id <> ?1 ORDER BY b.position",
    )?;
    let rows = q
        .query_map([parent], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, i64>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (id, kind, title, url, added) in rows {
        match (kind, url) {
            (1, Some(url)) if useful(&url) => out.push(Mark::Link { title, url, added }),
            (2, _) => {
                let inside = level(c, id, depth + 1)?;
                if !inside.is_empty() {
                    out.push(Mark::Folder { title, inside });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// A folder only this person can look into, removed afterwards.
pub struct Private(pub PathBuf);

impl Private {
    pub fn new(at: &Path) -> io::Result<Self> {
        for n in 0..100 {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
            let p = at.join(format!("favor-migrate-{}-{nanos}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&p) {
                Ok(()) => return Ok(Private(p)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The page every browser can import.
pub fn html(browsers: &[(String, Vec<Mark>)]) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    }
    fn walk(marks: &[Mark], out: &mut String) {
        out.push_str("<DL><p>\n");
        for m in marks {
            match m {
                Mark::Folder { title, inside } => {
                    out.push_str(&format!("<DT><H3>{}</H3>\n", esc(title)));
                    walk(inside, out);
                }
                Mark::Link { title, url, added } => out.push_str(&format!("<DT><A HREF=\"{}\" ADD_DATE=\"{}\">{}</A>\n", esc(url), added / 1_000_000, esc(title))),
            }
        }
        out.push_str("</DL><p>\n");
    }
    let mut out = String::from("<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n");
    let all: Vec<Mark> = browsers.iter().map(|(t, m)| Mark::Folder { title: t.clone(), inside: m.clone() }).collect();
    walk(&all, &mut out);
    out
}

/// Writes it into `dir` under a name nobody has yet.
pub fn save_html(dir: &Path, name: &str, browsers: &[(String, Vec<Mark>)]) -> io::Result<PathBuf> {
    use io::Write;
    fs::create_dir_all(dir)?;
    for n in 1..1000 {
        let p = dir.join(if n == 1 { format!("{name}.html") } else { format!("{name} {n}.html") });
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(html(browsers).as_bytes()).and_then(|()| f.sync_all()) {
                    let _ = fs::remove_file(&p);
                    return Err(e);
                }
                return Ok(p);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::find::tests::{put, windows};

    /// The tables as Firefox makes them.
    fn schema(c: &Connection) {
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE moz_origins (id INTEGER PRIMARY KEY, prefix TEXT NOT NULL, host TEXT NOT NULL, frecency INTEGER NOT NULL, recalc_frecency INTEGER NOT NULL DEFAULT 0, alt_frecency INTEGER, recalc_alt_frecency INTEGER NOT NULL DEFAULT 0, block_until_ms INTEGER, block_pages_until_ms INTEGER, UNIQUE (host, prefix));
             CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, rev_host LONGVARCHAR, visit_count INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0 NOT NULL, typed INTEGER DEFAULT 0 NOT NULL, frecency INTEGER DEFAULT -1 NOT NULL, last_visit_date INTEGER, guid TEXT, foreign_count INTEGER DEFAULT 0 NOT NULL, url_hash INTEGER DEFAULT 0 NOT NULL, description TEXT, preview_image_url TEXT, site_name TEXT, origin_id INTEGER REFERENCES moz_origins(id), recalc_frecency INTEGER NOT NULL DEFAULT 0, alt_frecency INTEGER, recalc_alt_frecency INTEGER NOT NULL DEFAULT 0);
             CREATE UNIQUE INDEX moz_places_guid_uniqueindex ON moz_places (guid);
             CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER DEFAULT NULL, parent INTEGER, position INTEGER, title LONGVARCHAR, keyword_id INTEGER, folder_type TEXT, dateAdded INTEGER, lastModified INTEGER, guid TEXT, syncStatus INTEGER NOT NULL DEFAULT 0, syncChangeCounter INTEGER NOT NULL DEFAULT 1);
             CREATE UNIQUE INDEX moz_bookmarks_guid_uniqueindex ON moz_bookmarks (guid);
             INSERT INTO moz_bookmarks (id, type, parent, position, title, guid) VALUES
               (1, 2, 0, 0, '', 'root________'), (2, 2, 1, 0, 'menu', 'menu________'), (3, 2, 1, 1, 'toolbar', 'toolbar_____'),
               (4, 2, 1, 2, 'tags', 'tags________'), (5, 2, 1, 3, 'unfiled', 'unfiled_____'), (6, 2, 1, 4, 'mobile', 'mobile______');",
        )
        .unwrap();
    }

    pub const CHROME: &str = r#"{"roots":{"bookmark_bar":{"children":[
        {"type":"url","name":"News <1>","url":"https://news.example.com/","date_added":"13300000000000000"},
        {"type":"url","name":"Settings","url":"chrome://settings"},
        {"type":"folder","name":"Work","children":[{"type":"url","name":"Mail","url":"https://mail.example.com:8443/a?b"}]},
        {"type":"folder","name":"Empty","children":[]}]},
        "other":{"name":"Other bookmarks","children":[{"type":"url","name":"Wiki","url":"https://wiki.example.org/"}]},
        "synced":{"name":"Mobile","children":[]}}}"#;

    #[test]
    fn chrome_and_its_relatives() {
        let m = chromium(CHROME.as_bytes());
        assert_eq!(count(&m), 3);
        assert_eq!(m[0], Mark::Link { title: "News <1>".into(), url: "https://news.example.com/".into(), added: 1_655_526_400_000_000 });
        assert!(matches!(&m[2], Mark::Folder { title, .. } if title == "Other bookmarks"));
        assert!(chromium(b"{\"roots\":").is_empty() && chromium(b"[]").is_empty());
    }

    #[test]
    fn every_profile_is_read_and_windows_is_left_alone() {
        let (win, temp) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let s = windows(win.path());
        let chrome = s.home.join("AppData/Local/Google/Chrome/User Data");
        put(chrome.join("Default/Bookmarks"), CHROME.as_bytes());
        put(chrome.join("Profile 1/Bookmarks"), CHROME.as_bytes());
        put(s.home.join("AppData/Roaming/Opera Software/Opera Stable/Bookmarks"), CHROME.as_bytes());
        put(s.home.join("AppData/Local/Vivaldi/User Data/Default/Bookmarks"), b"broken");
        let ff = s.home.join("AppData/Roaming/Mozilla/Firefox/Profiles/abc.default-release");
        fs::create_dir_all(&ff).unwrap();
        {
            let c = Connection::open(ff.join("places.sqlite")).unwrap();
            schema(&c);
            c.execute_batch(
                "INSERT INTO moz_places (id, url) VALUES (1, 'https://a.example/'), (2, 'place:sort=8');
                 INSERT INTO moz_bookmarks (type, fk, parent, position, title) VALUES (1, 1, 3, 0, 'A'), (1, 2, 3, 1, 'Recent');",
            )
            .unwrap();
        }
        let names: Vec<_> = read(&s, temp.path()).into_iter().map(|b| (b.name, count(&b.marks))).collect();
        assert_eq!(names, vec![("Chrome".into(), 3), ("Chrome 2".into(), 3), ("Opera".into(), 3), ("Firefox".into(), 1)]);
        assert_eq!(fs::read_dir(&ff).unwrap().count(), 1);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_page_for_any_browser() {
        let t = tempfile::tempdir().unwrap();
        let b = [("Chrome \"x\"".to_string(), chromium(CHROME.as_bytes()))];
        let one = save_html(t.path(), "Bookmarks", &b).unwrap();
        assert_ne!(save_html(t.path(), "Bookmarks", &b).unwrap(), one);
        let text = fs::read_to_string(one).unwrap();
        assert!(text.contains("News &lt;1&gt;") && text.contains("Chrome &quot;x&quot;") && text.matches("<DL>").count() == text.matches("</DL>").count());
    }

    #[test]
    fn bookmarks_of_safari() {
        use crate::plist::tests::{map, text, write};
        use crate::plist::Value;
        let link = |u: &str, t: &str| map(&[("URLString", text(u)), ("URIDictionary", map(&[("title", text(t))]))]);
        let folder = |t: &str, c: Vec<Value>| map(&[("Title", text(t)), ("Children", Value::List(c))]);
        let all = folder("", vec![
            folder("BookmarksMenu", vec![link("https://m.example/", "Меню")]),
            folder("BookmarksBar", vec![link("https://a.example/", "Первая"), folder("Работа", vec![link("https://b.example/", "B")]), link("file:///x", "нет")]),
            folder("com.apple.ReadingList", vec![]),
        ]);
        let m = safari(&write(&all));
        assert_eq!(count(&m), 3);
        assert_eq!(m[0], Mark::Link { title: "Первая".into(), url: "https://a.example/".into(), added: 0 });
        assert!(matches!(&m[2], Mark::Folder { title, .. } if title == "Menu"));
        assert!(safari(b"junk").is_empty());
    }

    #[test]
    fn one_browser_in_two_places() {
        let t = tempfile::tempdir().unwrap();
        let s = crate::find::tests::linux(t.path());
        let file = br#"{"roots":{"bookmark_bar":{"children":[{"name":"a","url":"https://a.example/"}]}}}"#;
        crate::find::tests::put(s.home.join(".config/google-chrome/Default/Bookmarks"), file);
        crate::find::tests::put(s.home.join(".var/app/com.google.Chrome/config/google-chrome/Default/Bookmarks"), file);
        assert_eq!(read(&s, t.path()).iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), vec!["Chrome", "Chrome 2"]);
    }
}
