//! Games of Steam: Steam itself keeps them in libraries on any disks, so a game goes from one
//! library to another, as Steam does it. Steam has to be closed: it writes the same files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use favor_config::tr;
use serde::{Deserialize, Serialize};

use crate::busy;
use crate::copy;
use crate::disk;
use crate::moving::{self, Control, Fail};

/// Valve's text format, in its order.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Text(String),
    Group(Vec<(String, Node)>),
}

impl Node {
    pub fn parse(text: &str) -> Option<Node> {
        let mut tokens = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '{' | '}' => tokens.push(Err(c)),
                '/' if chars.peek() == Some(&'/') => {
                    chars.by_ref().find(|c| *c == '\n');
                }
                '"' => {
                    let mut s = String::new();
                    loop {
                        match chars.next()? {
                            '"' => break,
                            '\\' => match chars.next()? {
                                'n' => s.push('\n'),
                                't' => s.push('\t'),
                                o => s.push(o),
                            },
                            o => s.push(o),
                        }
                    }
                    tokens.push(Ok(s));
                }
                c if c.is_whitespace() => {}
                _ => return None,
            }
        }
        let mut stack = vec![Vec::new()];
        let mut names = Vec::new();
        let mut it = tokens.into_iter().peekable();
        while let Some(t) = it.next() {
            match t {
                Err('}') => {
                    let group = stack.pop()?;
                    stack.last_mut()?.push((names.pop()?, Node::Group(group)));
                }
                Err(_) => return None,
                Ok(key) => match it.next()? {
                    Ok(v) => stack.last_mut()?.push((key, Node::Text(v))),
                    Err('{') => {
                        names.push(key);
                        stack.push(Vec::new());
                    }
                    Err(_) => return None,
                },
            }
        }
        (stack.len() == 1).then(|| Node::Group(stack.pop().unwrap_or_default()))
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Group(g) => g.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Node::Text(_) => None,
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        match self {
            Node::Group(g) => g.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Node::Text(_) => None,
        }
    }

    pub fn text(&self, key: &str) -> &str {
        match self.get(key) {
            Some(Node::Text(t)) => t,
            _ => "",
        }
    }

    fn items(&self) -> &[(String, Node)] {
        match self {
            Node::Group(g) => g,
            Node::Text(_) => &[],
        }
    }

    pub fn print(&self) -> String {
        fn q(s: &str) -> String {
            format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"))
        }
        fn put(n: &Node, depth: usize, out: &mut String) {
            let tabs = "\t".repeat(depth);
            for (k, v) in n.items() {
                match v {
                    Node::Text(t) => out.push_str(&format!("{tabs}{}\t\t{}\n", q(k), q(t))),
                    Node::Group(_) => {
                        out.push_str(&format!("{tabs}{}\n{tabs}{{\n", q(k)));
                        put(v, depth + 1, out);
                        out.push_str(&format!("{tabs}}}\n"));
                    }
                }
            }
        }
        let mut out = String::new();
        put(self, 0, &mut out);
        out
    }
}

/// Steam's own folders in the home folder: the package's and Flathub's.
pub fn roots(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for r in [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
        let Ok(p) = fs::canonicalize(home.join(r)) else { continue };
        if p.join("steamapps").is_dir() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Both copies of the list of libraries.
fn lists(root: &Path) -> [PathBuf; 2] {
    [root.join("steamapps/libraryfolders.vdf"), root.join("config/libraryfolders.vdf")]
}

fn read_list(root: &Path) -> Option<Node> {
    lists(root).iter().find_map(|p| Node::parse(&fs::read_to_string(p).ok()?))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Library {
    pub root: PathBuf,
    pub path: PathBuf,
    /// The games it had when Steam saw it last.
    pub apps: Vec<String>,
}

pub fn libraries(home: &Path) -> Vec<Library> {
    let mut out: Vec<Library> = Vec::new();
    for root in roots(home) {
        let own = Library { root: root.clone(), path: root.clone(), apps: vec![] };
        let list = read_list(&root);
        let listed = list.as_ref().and_then(|l| l.get("libraryfolders")).map(Node::items).unwrap_or_default();
        out.push(own);
        for (_, l) in listed {
            let path = PathBuf::from(l.text("path"));
            let apps = l.get("apps").map(Node::items).unwrap_or_default().iter().map(|(k, _)| k.clone()).collect();
            let real = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            match out.iter_mut().find(|o| o.path == real) {
                Some(o) => o.apps = apps,
                None if path.is_absolute() => out.push(Library { root: root.clone(), path: real, apps }),
                None => {}
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    pub id: String,
    pub name: String,
    pub library: Library,
    /// Its folder in `steamapps/common`.
    pub folder: String,
    pub size: u64,
    pub last_played: u64,
    /// Whole and not being updated.
    pub ready: bool,
}

fn manifest(steamapps: &Path, id: &str) -> PathBuf {
    steamapps.join(format!("appmanifest_{id}.acf"))
}

fn tool(id: &str, name: &str) -> bool {
    id == "228980" || ["Proton", "Steam Linux Runtime", "Steamworks Common"].iter().any(|t| name.starts_with(t))
}

/// Games on the disks that are connected.
pub fn games(home: &Path) -> Vec<Game> {
    let mut out: Vec<Game> = Vec::new();
    for library in libraries(home) {
        for e in fs::read_dir(library.path.join("steamapps")).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix("appmanifest_").and_then(|n| n.strip_suffix(".acf")) else { continue };
            let Some(m) = fs::read_to_string(e.path()).ok().and_then(|t| Node::parse(&t)) else { continue };
            let Some(app) = m.get("AppState") else { continue };
            let folder = app.text("installdir").to_string();
            let safe = !folder.is_empty() && !folder.contains('/') && !folder.starts_with('.');
            if app.text("appid") != id || !id.bytes().all(|b| b.is_ascii_digit()) || !safe || tool(id, app.text("name")) || out.iter().any(|g| g.id == id) {
                continue;
            }
            out.push(Game {
                id: id.into(),
                name: app.text("name").into(),
                folder,
                size: app.text("SizeOnDisk").parse().unwrap_or(0),
                last_played: app.text("LastPlayed").parse().unwrap_or(0),
                ready: app.text("StateFlags") == "4",
                library: library.clone(),
            });
        }
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    out
}

/// Steam runs: its lists are in its memory, and it writes them when it closes.
pub fn running(w: &busy::Watcher, home: &Path) -> bool {
    roots(home).iter().any(|r| {
        ["ubuntu12_32", "ubuntu12_64", "linux64", "steamrt64"].iter().any(|d| !w.who(&r.join(d), false).is_empty())
    })
}

fn close_steam() -> Fail {
    Fail::Refused(tr!("Сначала закройте Steam: он хранит список своих игр в памяти", "Close Steam first: it keeps the list of its games in memory", "Спершу закрийте Steam: він тримає список своїх ігор у пам'яті"))
}

fn save(p: &Path, text: &str) -> io::Result<()> {
    let new = p.with_extension("favor-new");
    fs::write(&new, text)?;
    fs::File::open(&new)?.sync_all()?;
    moving::changed();
    moving::rename(&new, p)
}

/// The library of the disk, made and told to Steam when there is none.
pub fn library_on(root: &Path, mount: &Path) -> Result<Library, Fail> {
    let mut list = read_list(root).ok_or_else(|| Fail::Refused(tr!("Steam ещё ни разу не запускался", "Steam has never been started", "Steam ще жодного разу не запускався")))?;
    let folders = list.get("libraryfolders").map(Node::items).unwrap_or_default();
    let on_disk = folders.iter().map(|(_, l)| PathBuf::from(l.text("path"))).find(|p| fs::canonicalize(p).is_ok_and(|p| p.starts_with(mount)));
    if let Some(path) = on_disk {
        let steamapps = path.join("steamapps");
        fs::create_dir_all(steamapps.join("common"))?;
        return Ok(Library { root: root.into(), path, apps: vec![] });
    }
    let path = mount.join("SteamLibrary");
    fs::create_dir_all(path.join("steamapps/common"))?;
    let next = folders.iter().filter_map(|(k, _)| k.parse::<u32>().ok()).max().map_or(0, |n| n + 1);
    let entry = [("path", path.to_string_lossy().into_owned()), ("label", String::new())];
    let entry = Node::Group(entry.into_iter().map(|(k, v)| (k.to_string(), Node::Text(v))).chain([("apps".to_string(), Node::Group(vec![]))]).collect());
    if let Some(Node::Group(g)) = list.get_mut("libraryfolders") {
        g.push((next.to_string(), entry));
    }
    write_lists(root, &list)?;
    Ok(Library { root: root.into(), path, apps: vec![] })
}

fn write_lists(root: &Path, list: &Node) -> io::Result<()> {
    let text = list.print();
    for p in lists(root).iter().filter(|p| p.parent().is_some_and(Path::is_dir)) {
        save(p, &text)?;
    }
    Ok(())
}

/// The list says where the game is; Steam believes the manifests more, but shows the list.
fn note_moved(game: &Game, to: &Path) -> io::Result<()> {
    let root = &game.library.root;
    let Some(mut list) = read_list(root) else { return Ok(()) };
    if let Some(Node::Group(g)) = list.get_mut("libraryfolders") {
        for (_, l) in g {
            let here = fs::canonicalize(l.text("path")).is_ok_and(|p| fs::canonicalize(to).is_ok_and(|t| t == p));
            if let Some(Node::Group(apps)) = l.get_mut("apps") {
                apps.retain(|(k, _)| *k != game.id);
                if here {
                    apps.push((game.id.clone(), Node::Text(game.size.to_string())));
                }
            }
        }
    }
    write_lists(root, &list)
}

/// What belongs to a game, from `steamapps`; the first is the game itself.
fn parts(id: &str, folder: &str) -> [PathBuf; 3] {
    [Path::new("common").join(folder), Path::new("compatdata").join(id), Path::new("workshop/content").join(id)]
}

/// Moves the game to the library on the disk connected at `mount`, or to Steam's own folder.
pub fn move_game(home: &Path, id: &str, mount: Option<&Path>, w: &busy::Watcher, c: &Control) -> Result<(), Fail> {
    if running(w, home) {
        return Err(close_steam());
    }
    let notes = home.join(crate::person::NOTES);
    let _lock = favor_config::create_user_dir(&notes).and_then(|()| moving::lock(&notes));
    let _lock = _lock.map_err(|_| Fail::Refused(tr!("Уже идёт другой перенос", "Another move is going on", "Уже триває інше перенесення")))?;
    tidy(home);
    let all = games(home);
    let game = all.iter().find(|g| g.id == id).ok_or(Fail::DiskGone)?;
    if !game.ready {
        return Err(Fail::Refused(tr!("Steam ещё не закончил загрузку или обновление игры", "Steam has not finished downloading or updating the game", "Steam ще не завершив завантаження або оновлення гри")));
    }
    let src = game.library.path.join("steamapps");
    if all.iter().any(|g| g.id != game.id && g.library.path == game.library.path && g.folder == game.folder) {
        return Err(Fail::Refused(tr!("В этой папке живёт ещё одна игра", "Another game lives in the same folder", "У цій теці живе ще одна гра")));
    }
    let to = match mount {
        Some(m) => library_on(&game.library.root, m)?.path,
        None => game.library.root.clone(),
    };
    let dst = to.join("steamapps");
    if fs::canonicalize(&dst).ok() == fs::canonicalize(&src).ok() {
        return Ok(());
    }
    let present: Vec<PathBuf> = parts(id, &game.folder).into_iter().filter(|p| src.join(p).exists()).collect();
    if present.is_empty() {
        return Err(Fail::Changed);
    }
    let mut trees = Vec::new();
    for p in &present {
        let who = (c.busy)(&src.join(p));
        if !who.is_empty() {
            return Err(Fail::Busy(who));
        }
        trees.push(copy::look(&src.join(p), c.stop)?);
    }
    let needs: u64 = trees.iter().map(|t| t.needs).sum();
    let (need, free) = (needs + needs / 50 + (64 << 20), disk::space(&dst).1);
    if free < need {
        return Err(Fail::Room { need, free });
    }
    // Until the manifest is there, Steam knows nothing of the new files, and they may go.
    let undo = |e: Fail| {
        for p in &present {
            let _ = moving::remove(&unfinished(&dst.join(p)));
        }
        if !dst.is_dir() && !matches!(e, Fail::Cancelled) { Fail::DiskGone } else { e }
    };
    let total: u64 = trees.iter().map(|t| t.bytes).sum();
    let mut before = 0;
    for (p, tree) in present.iter().zip(&trees) {
        let at = unfinished(&dst.join(p));
        let copied = (|| {
            if dst.join(p).exists() {
                return Err(Fail::Refused(tr!("На диске уже есть {}", "The disk already has {}", "На диску вже є {}", dst.join(p).display())));
            }
            fs::create_dir_all(at.parent().unwrap_or(&dst))?;
            moving::remove(&at)?;
            let report = |s, done, _| (c.report)(s, before + done, total);
            copy::copy(tree, &src.join(p), &at, None, &Control { report: &report, ..*c })
        })();
        copied.map_err(undo)?;
        before += tree.bytes;
    }
    for (p, tree) in present.iter().zip(&trees) {
        if !copy::look(&src.join(p), c.stop).map_err(undo)?.same(tree) || running(w, home) {
            return Err(undo(Fail::Changed));
        }
    }
    let mut placed = Vec::new();
    // From now on until the end an interrupted move is finished or undone by [`tidy`].
    let note = moved_note(&dst, id);
    let moved = Moved { src: src.clone(), folder: game.folder.clone(), id: moving::new_id() };
    let result = (|| -> Result<(), Fail> {
        // The library it leaves has the same number: a path alone may lead to another computer's.
        save(&leaving(&src, id), &moved.id)?;
        save(&note, &serde_json::to_string(&moved).map_err(io::Error::from)?)?;
        for p in &present {
            moving::rename(&unfinished(&dst.join(p)), &dst.join(p))?;
            placed.push(p);
        }
        let list = Path::new("workshop").join(format!("appworkshop_{}.acf", game.id));
        if let Ok(text) = fs::read_to_string(src.join(&list)) {
            fs::create_dir_all(dst.join("workshop"))?;
            save(&dst.join(&list), &text)?;
        }
        copy::sync(&dst)?;
        // From here on the game is in its new place.
        save(&manifest(&dst, id), &fs::read_to_string(manifest(&src, id))?)?;
        copy::sync(&dst)?;
        Ok(())
    })();
    if let Err(e) = result {
        // While the manifest is there the game may be taken for a whole one.
        if moving::remove(&manifest(&dst, id)).is_ok() {
            for p in placed {
                let _ = moving::remove(&dst.join(p));
            }
            let _ = moving::remove(&note).and_then(|()| moving::remove(&leaving(&src, id)));
        }
        return Err(undo(e));
    }
    (c.report)(moving::Stage::Cleaning, 0, 0);
    if let Err(e) = finish(&note) {
        eprintln!("favor-place: Steam {id}: {e}");
    }
    if let Err(e) = note_moved(game, &to) {
        eprintln!("favor-place: Steam {id}: {e}");
    }
    Ok(())
}

fn unfinished(p: &Path) -> PathBuf {
    let mut n = std::ffi::OsString::from(".favor-new-");
    n.push(p.file_name().unwrap_or_default());
    p.with_file_name(n)
}

/// The manifest first: without it the rest is no game any more.
fn drop_old(id: &str, folder: &str, src: &Path) -> io::Result<()> {
    moving::remove(&manifest(src, id))?;
    moving::remove(&src.join("workshop").join(format!("appworkshop_{id}.acf")))?;
    moving::remove(&src.join("shadercache").join(id))?;
    for p in parts(id, folder) {
        moving::remove(&src.join(p))?;
    }
    Ok(())
}

fn moved_note(steamapps: &Path, id: &str) -> PathBuf {
    steamapps.join(format!(".favor-moved-{id}"))
}

/// In the library the game goes to, until nothing is left of it in the other.
#[derive(Serialize, Deserialize)]
struct Moved {
    src: PathBuf,
    folder: String,
    id: String,
}

fn leaving(steamapps: &Path, id: &str) -> PathBuf {
    steamapps.join(format!(".favor-leaving-{id}"))
}

/// The game in `a` has not been played or updated since `then`, and all of it is in `b`.
fn spare(id: &str, folder: &str, a: &Path, b: &Path, then: std::time::SystemTime) -> bool {
    parts(id, folder).iter().filter(|p| moving::there(&a.join(p))).all(|p| copy::covers(&a.join(p), &b.join(p)) && copy::quiet_since(&a.join(p), then))
}

/// A move that was cut short while the game changed its place.
fn finish(note: &Path) -> io::Result<()> {
    let name = note.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (Some(id), Some(dst)) = (name.strip_prefix(".favor-moved-"), note.parent()) else { return Ok(()) };
    let Moved { src, folder, id: number } = serde_json::from_str(&fs::read_to_string(note)?)?;
    let folder = folder.as_str();
    if !src.is_dir() || folder.contains('/') || folder.starts_with('.') || folder.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    // The other library is not connected, or it is one of another computer under the same name.
    if fs::read_to_string(leaving(&src, id)).ok().as_deref() != Some(number.as_str()) {
        return Ok(());
    }
    let (old, new) = (manifest(&src, id), manifest(dst, id));
    match (old.exists(), new.exists()) {
        // In its new place. What the old one still has is what was being removed.
        (false, true) => drop_old(id, folder, &src)?,
        (true, true) => {
            let then = fs::metadata(note)?.modified()?;
            if spare(id, folder, &src, dst, then) {
                drop_old(id, folder, &src)?;
            } else if spare(id, folder, dst, &src, then) {
                // It was played in the old place since.
                drop_old(id, folder, dst)?;
            } else {
                // Each has something the other has not. Steam shows both, and the person removes one.
                eprintln!("favor-place: Steam {id}: {}, {}", src.display(), dst.display());
            }
        }
        (true, false) => {
            for p in parts(id, folder) {
                // Still there in the old place: this one is the copy.
                if moving::there(&src.join(&p)) {
                    moving::remove(&dst.join(&p))?;
                }
            }
            moving::remove(&dst.join("workshop").join(format!("appworkshop_{id}.acf")))?;
        }
        (false, false) => {}
    }
    moving::remove(note)?;
    moving::remove(&leaving(&src, id))
}

/// What an interrupted move left.
pub fn tidy(home: &Path) {
    for l in libraries(home) {
        for e in fs::read_dir(l.path.join("steamapps")).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".favor-moved-") {
                if let Err(err) = finish(&e.path()) {
                    eprintln!("favor-place: {}: {err}", e.path().display());
                }
            }
        }
        // Files that were not written to the end.
        for d in ["steamapps", "steamapps/workshop", "config"] {
            for e in fs::read_dir(l.path.join(d)).into_iter().flatten().flatten() {
                if e.path().extension().is_some_and(|x| x == "favor-new") {
                    let _ = moving::remove(&e.path());
                }
            }
        }
        for d in ["common", "compatdata", "workshop/content"] {
            for e in fs::read_dir(l.path.join("steamapps").join(d)).into_iter().flatten().flatten() {
                if e.file_name().to_string_lossy().starts_with(".favor-new-") {
                    let _ = moving::remove(&e.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bed {
        t: tempfile::TempDir,
        w: busy::Watcher,
    }

    impl Bed {
        fn new() -> Self {
            let b = Bed { t: tempfile::tempdir().unwrap(), w: busy::Watcher::start() };
            let s = b.root().join("steamapps");
            for d in ["common/Dota 2/bin", "compatdata/570/pfx", "workshop/content/570/1", "shadercache/570"] {
                fs::create_dir_all(s.join(d)).unwrap();
            }
            fs::create_dir_all(b.root().join("config")).unwrap();
            fs::create_dir_all(b.disk()).unwrap();
            fs::write(s.join("common/Dota 2/bin/game"), vec![7; 2_000_000]).unwrap();
            fs::write(s.join("workshop/appworkshop_570.acf"), "w").unwrap();
            std::os::unix::fs::symlink("/x", s.join("compatdata/570/pfx/z:")).unwrap();
            fs::write(manifest(&s, "570"), "\"AppState\"\n{\n\t\"appid\"\t\t\"570\"\n\t\"name\"\t\t\"Dota 2\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"installdir\"\t\t\"Dota 2\"\n\t\"SizeOnDisk\"\t\t\"2000000\"\n}\n").unwrap();
            let list = format!("\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"570\"\t\t\"2000000\"\n\t\t}}\n\t}}\n}}\n", b.root().display());
            for p in lists(&b.root()) {
                fs::write(p, &list).unwrap();
            }
            b
        }
        fn home(&self) -> PathBuf {
            self.t.path().canonicalize().unwrap()
        }
        fn root(&self) -> PathBuf {
            self.home().join(".local/share/Steam")
        }
        fn disk(&self) -> PathBuf {
            self.home().join("disk")
        }
        fn go(&self, to: Option<&Path>, stop: &dyn Fn() -> bool) -> Result<(), Fail> {
            move_game(&self.home(), "570", to, &self.w, &Control { stop, report: &|_, _, _| {}, as_root: false, busy: &|p| self.w.who(p, false) })
        }
        fn at(&self) -> PathBuf {
            let g = games(&self.home());
            assert_eq!(g.len(), 1);
            let s = g[0].library.path.join("steamapps");
            assert_eq!(fs::metadata(s.join("common/Dota 2/bin/game")).unwrap().len(), 2_000_000);
            assert!(s.join("compatdata/570/pfx/z:").is_symlink() && s.join("workshop/content/570/1").is_dir() && s.join("workshop/appworkshop_570.acf").is_file());
            g[0].library.path.clone()
        }
    }

    #[test]
    fn a_game_goes_to_another_library_and_back() {
        let b = Bed::new();
        b.go(Some(&b.disk()), &|| false).unwrap();
        assert_eq!(b.at(), b.disk().join("SteamLibrary"));
        assert!(!b.root().join("steamapps/common/Dota 2").exists() && !b.root().join("steamapps/shadercache/570").exists());
        for p in lists(&b.root()) {
            let n = Node::parse(&fs::read_to_string(p).unwrap()).unwrap();
            let l = n.get("libraryfolders").unwrap();
            assert!(l.get("0").unwrap().get("apps").unwrap().items().is_empty());
            assert_eq!(l.get("1").unwrap().get("apps").unwrap().text("570"), "2000000");
        }
        // The second time the library is there already.
        b.go(None, &|| false).unwrap();
        assert_eq!(b.at(), b.root());
        b.go(Some(&b.disk()), &|| false).unwrap();
        assert_eq!(libraries(&b.home()).len(), 2);
        assert_eq!(libraries(&b.home())[1].apps, ["570"]);
    }

    #[test]
    fn stopped_or_running_everything_stays() {
        for at in 0..25 {
            let b = Bed::new();
            let n = std::cell::Cell::new(0);
            let stop = || {
                n.set(n.get() + 1);
                n.get() > at
            };
            let done = b.go(Some(&b.disk()), &stop).is_ok();
            assert_eq!(b.at() == b.root(), !done);
            let common = b.disk().join("SteamLibrary/steamapps/common");
            assert_eq!(fs::read_dir(common).map(|d| d.count()).unwrap_or(0), usize::from(done));
        }
        let b = Bed::new();
        let bin = b.root().join("ubuntu12_32");
        fs::create_dir(&bin).unwrap();
        let mut steam = std::process::Command::new("sleep").arg("30").current_dir(&bin).spawn().unwrap();
        let r = b.go(Some(&b.disk()), &|| false);
        steam.kill().unwrap();
        steam.wait().unwrap();
        assert!(matches!(r, Err(Fail::Refused(_))));
        assert_eq!(b.at(), b.root());
        fs::create_dir_all(b.disk().join("SteamLibrary/steamapps/common/Dota 2")).unwrap();
        assert!(matches!(b.go(Some(&b.disk()), &|| false), Err(Fail::Refused(_))), "somebody's folder is not touched");
        assert!(b.disk().join("SteamLibrary/steamapps/common/Dota 2").is_dir());
        assert_eq!(b.at(), b.root());
    }

    fn age(dir: &Path) {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
        for e in fs::read_dir(dir).unwrap().flatten() {
            let m = e.metadata().unwrap();
            if m.is_dir() {
                age(&e.path());
            } else if m.is_file() {
                fs::File::options().write(true).open(e.path()).unwrap().set_modified(old).unwrap();
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Fate {
        Here,
        Gone,
        /// Another computer's disk with the same library and the same game.
        Foreign,
    }

    const SAVE: &str = "compatdata/570/pfx/save";

    fn has(s: &Path) -> bool {
        let file = |p: &str, n| fs::metadata(s.join(p)).is_ok_and(|m| m.len() == n);
        manifest(s, "570").is_file() && file("common/Dota 2/bin/game", 20_000) && file("common/Dota 2/b", 1) && s.join("compatdata/570/pfx/z:").is_symlink() && s.join("workshop/content/570/1").is_dir()
    }

    /// Steam starts the game in this library, if it knows of it there, and the game saves.
    fn play(s: &Path, what: &str) -> bool {
        let known = manifest(s, "570").is_file() && !s.join("theirs").exists();
        if known && has(s) {
            fs::write(s.join(SAVE), what).unwrap();
            let text = fs::read_to_string(manifest(s, "570")).unwrap();
            fs::write(manifest(s, "570"), text).unwrap();
            return true;
        }
        false
    }

    /// The power goes after `first` changes of the move, then after `second` of tidying up.
    /// `plays`: in the old library, in the new one.
    fn cut_short(back: bool, first: u32, second: Option<u32>, fate: Fate, plays: [bool; 2]) -> [bool; 2] {
        let b = Bed { w: busy::Watcher::blind(), ..Bed::new() };
        let s = b.root().join("steamapps");
        fs::write(s.join("common/Dota 2/bin/game"), vec![7; 20_000]).unwrap();
        fs::write(s.join("common/Dota 2/b"), "1").unwrap();
        fs::write(s.join(SAVE), "first").unwrap();
        age(&s);
        if back {
            b.go(Some(&b.disk()), &|| false).unwrap();
        }
        let far = b.disk().join("SteamLibrary/steamapps");
        let (src, dst) = if back { (far.clone(), s) } else { (s, far.clone()) };
        let to = (!back).then(|| b.disk());
        let cut = moving::cut::after(first, || b.go(to.as_deref(), &|| false).unwrap());
        let aside = b.home().join("aside");
        let check = |saves: &[&str]| {
            let all = [src.clone(), dst.clone(), aside.join("SteamLibrary/steamapps")];
            let good = |save: &&str| all.iter().any(|s| has(s) && fs::read(s.join(SAVE)).is_ok_and(|t| t == save.as_bytes()));
            assert!(saves.iter().all(good), "{saves:?} are not in a whole game");
        };
        check(&["first"]);
        if fate != Fate::Here {
            fs::rename(b.disk(), &aside).unwrap();
        }
        if fate == Fate::Foreign {
            fs::create_dir_all(far.join("common/Dota 2")).unwrap();
            fs::create_dir_all(far.join("compatdata/570")).unwrap();
            fs::write(far.join("common/Dota 2/theirs"), "1").unwrap();
            fs::write(far.join("theirs"), "1").unwrap();
            fs::write(manifest(&far, "570"), "\"AppState\"\n{\n}\n").unwrap();
        }
        let mut saves = vec![];
        for (s, on, what) in [(&src, plays[0], "old one"), (&dst, plays[1], "new one")] {
            if on && play(s, what) {
                saves.push(what);
            }
        }
        let both = saves.len() == 2;
        if saves.is_empty() {
            saves.push("first");
        }
        check(&saves);
        let again = moving::cut::after(second.unwrap_or(u32::MAX), || tidy(&b.home()));
        check(&saves);
        if fate == Fate::Foreign {
            assert!(far.join("common/Dota 2/theirs").is_file() && manifest(&far, "570").is_file());
            fs::remove_dir_all(b.disk()).unwrap();
        }
        if fate != Fate::Here {
            fs::rename(&aside, b.disk()).unwrap();
        }
        for _ in 0..2 {
            tidy(&b.home());
            check(&saves);
        }
        if !both {
            assert!(has(&src) != has(&dst) && manifest(&src, "570").exists() != manifest(&dst, "570").exists());
            assert!(!src.join("common/Dota 2").exists() || !dst.join("common/Dota 2").exists());
        }
        for s in [&src, &dst] {
            for d in ["", "common", "compatdata", "workshop/content"] {
                for e in fs::read_dir(s.join(d)).into_iter().flatten().flatten() {
                    // The number alone, when nothing had been begun by it.
                    let name = e.file_name().to_string_lossy().into_owned();
                    assert!(!name.contains("favor") || name == ".favor-leaving-570", "{name} is left");
                }
            }
        }
        // Once more: it goes, or says why not.
        let r = b.go(to.as_deref(), &|| false);
        assert!(r.is_ok() || both, "{r:?}");
        check(&saves);
        [cut, again]
    }

    #[test]
    fn the_power_goes_anywhere() {
        let lanes: Vec<_> = [false, true].into_iter().flat_map(|b| [Fate::Here, Fate::Gone, Fate::Foreign].map(|f| (b, f))).collect();
        let count = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|s| {
            for (back, fate) in lanes {
                let count = &count;
                s.spawn(move || {
                    for first in 1.. {
                        let mut more = false;
                        for plays in [[false; 2], [true, false], [false, true], [true, true]] {
                            for n in 1.. {
                                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let go = || cut_short(back, first, Some(n), fate, plays);
                                let cut = std::panic::catch_unwind(go).unwrap_or_else(|_| panic!("back {back}, {fate:?}, {first}, {n}, {plays:?}"));
                                more |= cut[0];
                                if !cut[1] {
                                    break;
                                }
                            }
                        }
                        if !more {
                            break;
                        }
                    }
                });
            }
        });
        eprintln!("Steam: {}", count.into_inner());
    }

    #[test]
    fn the_format_comes_out_as_it_was() {
        let text = "\"a\"\n{\n\t\"k \\\"q\\\"\"\t\t\"v\\\\w\"\n\t\"g\"\n\t{\n\t}\n}\n";
        assert_eq!(Node::parse(text).unwrap().print(), text);
        assert_eq!(Node::parse("\"a\" {"), None);
        assert_eq!(Node::parse("junk"), None);
    }
}
