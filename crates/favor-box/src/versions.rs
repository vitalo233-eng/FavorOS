//! One program in several places: two boxes, or a box and FavorOS (Flathub counts too). The
//! person is asked once which one to use, at the first start, and the answer is kept
//! (`favor_config::versions`). Settings → Program environments, the menu of the program and
//! `favor-box choices` / `favor-box choose` change it.
//!
//! Commands: every box notes what it has in `.commands`; from that come the host's commands in
//! `boxes/bin` (last on PATH) and, where FavorOS has the command too, in `boxes/bin-first`
//! (first on PATH, only in terminals: the system itself never gets a replaced command).
//! Menu entries: one of a program's entries stays visible, the others are marked and hidden.

use crate::export;
use favor_config::versions::{self as store, Choice, Choices, FLATPAK, SYSTEM};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A command in one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// A box, or [`SYSTEM`].
    pub place: String,
    pub package: String,
    /// The person installed it; otherwise it only came along with something and is no reason
    /// for a question.
    pub own: bool,
}

pub type Table = BTreeMap<String, Vec<Variant>>;

const NOTE: &str = ".commands";

/// Commands FavorOS never lends to a box: the way into the system and its package managers.
const KEPT: [&str; 32] = [
    "sh", "bash", "su", "sudo", "sudoedit", "doas", "login", "passwd", "mount", "umount", "systemctl", "journalctl", "init",
    "reboot", "poweroff", "shutdown", "halt", "env", "clear", "reset", "stty", "tty", "apt", "apt-get", "apt-cache", "dpkg", "dnf",
    "yum", "rpm", "pacman", "yay", "paru",
];

fn kept(name: &str) -> bool {
    name.starts_with("favor-") || KEPT.contains(&name)
}

/// Writes down what box folder `dir` has.
pub fn note(dir: &Path, commands: &BTreeMap<String, Variant>) {
    let text: String = commands.iter().map(|(n, v)| format!("{n}\t{}\t{}\n", v.package, if v.own { "own" } else { "along" })).collect();
    let path = dir.join(NOTE);
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        let _ = fs::create_dir_all(dir);
        let _ = fs::write(path, text);
    }
}

/// What the person is asked about: at least two places have it because they wanted it there.
fn own_places(v: &[Variant]) -> Vec<&str> {
    v.iter().filter(|v| v.own).map(|v| v.place.as_str()).collect()
}

pub fn contested(v: &[Variant]) -> bool {
    own_places(v).len() > 1
}

/// The commands of all boxes, FavorOS's own first where a person has the same in a box.
pub fn table(boxes: &Path, host_has: &dyn Fn(&str) -> bool) -> Table {
    let mut dirs: Vec<PathBuf> = fs::read_dir(boxes).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join(NOTE).is_file()).collect();
    dirs.sort();
    let mut out = Table::new();
    for d in dirs {
        let place = d.file_name().unwrap_or_default().to_string_lossy().into_owned();
        for l in fs::read_to_string(d.join(NOTE)).unwrap_or_default().lines() {
            let mut f = l.split('\t');
            let (Some(name), Some(package), Some(own)) = (f.next(), f.next(), f.next()) else { continue };
            out.entry(name.to_string()).or_default().push(Variant { place: place.clone(), package: package.into(), own: own == "own" });
        }
    }
    out.retain(|name, v| {
        if !host_has(name) {
            return true;
        }
        if kept(name) || !v.iter().any(|v| v.own) {
            return false;
        }
        v.insert(0, Variant { place: SYSTEM.into(), package: String::new(), own: true });
        true
    });
    out
}

const MARK: &str = "# favor-box: ";

fn shim_place(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix(MARK))
}

/// Boxes from before this was noted: their commands are known by what is in `boxes/bin`.
fn note_older(boxes: &Path, dest: &Path) {
    let mut found: BTreeMap<String, BTreeMap<String, Variant>> = BTreeMap::new();
    for e in fs::read_dir(dest).into_iter().flatten().flatten() {
        let Ok(text) = fs::read_to_string(e.path()) else { continue };
        let Some(place) = shim_place(&text).filter(|p| boxes.join(p).is_dir() && !boxes.join(p).join(NOTE).exists()) else { continue };
        let v = Variant { place: place.into(), package: String::new(), own: !text.contains("# came along\n") };
        found.entry(place.to_string()).or_default().insert(e.file_name().to_string_lossy().into_owned(), v);
    }
    for (place, commands) in found {
        note(&boxes.join(place), &commands);
    }
}

/// Folder of the commands FavorOS has as well.
pub fn first_dir(boxes: &Path) -> PathBuf {
    boxes.join("bin-first")
}

/// The host's commands from what the boxes have.
pub fn rebuild(boxes: &Path, dest: &Path, host_has: &dyn Fn(&str) -> bool) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    let _ = fs::create_dir_all(dest);
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(boxes.join(".versions.lock"));
    if let Ok(l) = &lock {
        // SAFETY: flock on an open file; released when it is closed.
        unsafe { libc::flock(l.as_raw_fd(), libc::LOCK_EX) };
    }
    note_older(boxes, dest);
    let first = first_dir(boxes);
    let mut here: BTreeMap<PathBuf, String> = BTreeMap::new();
    for (name, v) in table(boxes, host_has) {
        if v[0].place == SYSTEM {
            here.insert(first.join(&name), format!("#!/bin/sh\n{MARK}{SYSTEM}\nexec /usr/bin/favor-box pick {SYSTEM} {name} \"$@\"\n"));
            continue;
        }
        let path = dest.join(&name);
        // Without an answer: what the person installed, and of that what has run until now.
        let before = fs::read_to_string(&path).ok().and_then(|t| shim_place(&t).map(str::to_string));
        let best = v.iter().max_by_key(|x| (x.own, before.as_deref() == Some(x.place.as_str()))).map(|x| (x.own, before.as_deref() == Some(x.place.as_str())));
        let Some(p) = v.iter().find(|x| Some((x.own, before.as_deref() == Some(x.place.as_str()))) == best).map(|x| &x.place) else { continue };
        let how = if v.len() > 1 { "pick" } else { "exec" };
        here.insert(path, format!("#!/bin/sh\n{MARK}{p}\nexec /usr/bin/favor-box {how} {p} {name} \"$@\"\n"));
    }
    if here.keys().any(|p| p.starts_with(&first)) {
        let _ = fs::create_dir_all(&first);
    }
    for (path, text) in &here {
        if fs::read_to_string(path).ok().as_deref() != Some(text.as_str()) {
            // Replaced as a whole: a shell may be reading the old one.
            let tmp = path.with_file_name(format!(".{}.new", path.file_name().unwrap_or_default().to_string_lossy()));
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
                let _ = fs::rename(&tmp, path);
            }
        }
    }
    for e in [dest, &first].into_iter().flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten()) {
        if !here.contains_key(&e.path()) && fs::read_to_string(e.path()).is_ok_and(|t| shim_place(&t).is_some()) {
            let _ = fs::remove_file(e.path());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Menu entries

/// A program's menu entry in one place.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub place: String,
    pub path: PathBuf,
    /// The file name in the menu, without `.desktop`.
    pub id: String,
    /// The name the program's own entry has.
    original: String,
    pub name: String,
    /// Without our marks.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppGroup {
    pub key: String,
    pub apps: Vec<App>,
}

/// Where the menu lies: the person's entries (ours among them), Flathub's and FavorOS's.
#[derive(Debug, Clone)]
pub struct Menu {
    pub own: PathBuf,
    pub others: Vec<(&'static str, PathBuf)>,
}

impl Menu {
    pub fn of_the_person() -> Self {
        let own = export::apps_dir();
        let flatpak = favor_config::favor_root().join("flatpak/exports/share/applications");
        let user = own.with_file_name("flatpak").join("exports/share/applications");
        Menu { own, others: vec![(FLATPAK, flatpak), (FLATPAK, user), (SYSTEM, "/usr/share/applications".into())] }
    }
}

const ASK: &str = "favor-box ask-app ";
/// In an entry of ours that stands before one of Flathub or FavorOS: the file it stands for.
const KEY_STANDS_FOR: &str = "X-FavorVersionOf";

/// The entry as it was before [`mark`].
pub fn unmark(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skip = false;
    for l in text.lines() {
        if std::mem::take(&mut skip) {
            continue;
        }
        if l.starts_with(&format!("{}=", store::KEY_HIDDEN)) {
            // The `NoDisplay=true` below is ours too.
            skip = true;
            continue;
        }
        if [store::KEY_PROGRAM, store::KEY_PLACE, store::KEY_PLACES, store::KEY_IDS, KEY_STANDS_FOR]
            .iter()
            .any(|k| l.strip_prefix(k).is_some_and(|r| r.starts_with('=')))
        {
            continue;
        }
        match l.strip_prefix("Exec=").and_then(|e| e.strip_prefix(ASK)).and_then(|e| e.split_once(" -- ")) {
            Some((_, exec)) => out.push_str(&format!("Exec={exec}")),
            None => out.push_str(l),
        }
        out.push('\n');
    }
    out
}

/// The first field code of a command line (`%U`), for the files a program is started with.
fn field_code(exec: &str) -> &str {
    exec.split_whitespace().find(|t| matches!(*t, "%f" | "%F" | "%u" | "%U")).unwrap_or("")
}

struct Marks<'a> {
    group: &'a AppGroup,
    app: &'a App,
    hidden: bool,
    ask: bool,
}

fn mark(m: &Marks) -> String {
    let (key, place) = (&m.group.key, &m.app.place);
    let all = |f: fn(&App) -> &str| m.group.apps.iter().map(|a| format!("{};", f(a))).collect::<String>();
    let mut out = String::new();
    for l in m.app.text.lines() {
        match l.trim_start().strip_prefix("Exec=").filter(|_| m.ask) {
            Some(exec) => {
                let code = field_code(exec);
                out.push_str(&format!("Exec={ASK}{key} {place}{}{code} -- {exec}", if code.is_empty() { "" } else { " " }));
            }
            // Started past the command line, the question would not be asked.
            None if m.ask && l.trim_start().starts_with("DBusActivatable=") => continue,
            None => out.push_str(l),
        }
        out.push('\n');
        if l.trim() == "[Desktop Entry]" {
            out.push_str(&format!("{}={key}\n{}={place}\n", store::KEY_PROGRAM, store::KEY_PLACE));
            out.push_str(&format!("{}={}\n{}={}\n", store::KEY_PLACES, all(|a| &a.place), store::KEY_IDS, all(|a| &a.id)));
            if matches!(place.as_str(), SYSTEM | FLATPAK) {
                out.push_str(&format!("{KEY_STANDS_FOR}={}\n", m.app.path.display()));
            }
            if m.hidden {
                out.push_str(&format!("{}=true\nNoDisplay=true\n", store::KEY_HIDDEN));
            }
        }
    }
    out
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
}

/// `org.gimp.GIMP` → `gimp`: what programs of different builds are recognized by.
fn short_id(id: &str) -> String {
    let id = id.to_lowercase();
    let mut parts = id.rsplit('.');
    let last = parts.next().unwrap_or("");
    match last {
        "desktop" | "app" | "client" | "application" => parts.next().unwrap_or(last).to_string(),
        _ => last.to_string(),
    }
}

fn desktop_files(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut v: Vec<(PathBuf, String)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "desktop"))
        .filter_map(|p| Some((p.clone(), fs::read_to_string(p).ok()?)))
        .collect();
    v.sort();
    v
}

fn stem(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn is_ours(text: &str) -> bool {
    value(text, KEY_STANDS_FOR).is_some()
}

/// Every program that is in the menu from more than one place.
pub fn groups(menu: &Menu) -> Vec<AppGroup> {
    let mut apps: Vec<App> = vec![];
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut add = |place: &str, path: PathBuf, id: String, original: String, text: String| {
        let text = unmark(&text);
        if !export::in_menu(&text) {
            return;
        }
        let Some(name) = value(&text, "Name").map(str::to_string) else { return };
        apps.push(App { place: place.into(), path, id, original, name, text });
    };
    for (path, text) in desktop_files(&menu.own) {
        let id = stem(&path);
        match value(&text, "X-FavorBox").map(str::to_string) {
            Some(b) if id.starts_with(&format!("{}{b}-", export::PREFIX)) => {
                let original = id[export::PREFIX.len() + b.len() + 1..].to_string();
                add(&b, path, id, original, text);
            }
            // The hidden entry of a box for links (`x-scheme-handler`).
            Some(_) => {}
            None if is_ours(&text) => {}
            // The person's own entry goes before the one of the system.
            None => {
                taken.insert(id);
            }
        }
    }
    for (place, dir) in &menu.others {
        for (path, text) in desktop_files(dir) {
            let id = stem(&path);
            if taken.insert(id.clone()) {
                add(place, path, id.clone(), id, text);
            }
        }
    }
    let mut by_key: BTreeMap<String, Vec<App>> = BTreeMap::new();
    for a in apps {
        by_key.entry(short_id(&a.original)).or_default().push(a);
    }
    let mut out: Vec<AppGroup> = vec![];
    for (key, list) in by_key {
        // Of one short id: the same file name or the same program name.
        let mut parts: Vec<Vec<App>> = vec![];
        for a in list {
            let same = |b: &App| a.original.eq_ignore_ascii_case(&b.original) || a.name.eq_ignore_ascii_case(&b.name);
            match parts.iter_mut().find(|p| p.iter().any(same)) {
                // Two entries of one place are two programs to that place.
                Some(p) if p.iter().all(|b| b.place != a.place) => p.push(a),
                _ => parts.push(vec![a]),
            }
        }
        parts.retain(|p| p.len() > 1);
        let one = parts.len() == 1;
        for mut p in parts {
            p.sort_by_key(|a| place_order(&a.place));
            let key = if one { key.clone() } else { p[0].original.to_lowercase() };
            if key.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c)) && !key.starts_with('-') {
                out.push(AppGroup { key, apps: p });
            }
        }
    }
    out
}

fn place_order(place: &str) -> usize {
    [SYSTEM, FLATPAK, "ubuntu", "debian", "fedora", "arch"].iter().position(|p| *p == place).unwrap_or(9)
}

impl AppGroup {
    fn places(&self) -> Vec<&str> {
        self.apps.iter().map(|a| a.place.as_str()).collect()
    }

    pub fn chosen(&self, c: &Choices) -> Option<&App> {
        let p = c.apps.get(&self.key)?.valid(&self.places())?;
        self.apps.iter().find(|a| a.place == p)
    }

    pub fn at(&self, place: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.place == place)
    }
}

/// Written beside and moved over: the entry may belong to root or to the person.
fn put(path: &Path, text: &str) {
    if fs::read_to_string(path).ok().as_deref() == Some(text) {
        return;
    }
    let tmp = path.with_extension("desktop-new");
    let _ = fs::remove_file(&tmp);
    if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

/// One entry of each program in the menu. `pinned`: what is in the dock stays visible until the
/// person has chosen.
pub fn arrange(menu: &Menu, choices: &Choices, pinned: &[String]) {
    let mut done: BTreeSet<PathBuf> = BTreeSet::new();
    for g in groups(menu) {
        let chosen = g.chosen(choices);
        let is_pinned = |a: &&App| pinned.iter().any(|p| p.eq_ignore_ascii_case(&a.id));
        let visible = chosen.or_else(|| g.apps.iter().find(is_pinned)).unwrap_or(&g.apps[0]);
        // Links of the program (`x-scheme-handler`) go to the version in use.
        let links = menu.own.join(format!("{}.desktop", visible.original));
        let for_links = visible.id != visible.original && export::handles_schemes(&visible.text) && {
            fs::read_to_string(&links).map(|t| is_ours(&t) || value(&t, "X-FavorBox-Alias").is_some()).unwrap_or(true)
        };
        if for_links {
            put(&links, &export::alias_entry(&visible.text, &visible.place));
            done.insert(links.clone());
        }
        for a in &g.apps {
            let m = Marks { group: &g, app: a, hidden: a.id != visible.id || a.place != visible.place, ask: chosen.is_none() };
            let at = menu.own.join(format!("{}.desktop", a.id));
            if for_links && at == links {
                continue;
            }
            put(&at, &mark(&m));
            done.insert(at);
        }
    }
    for (path, text) in desktop_files(&menu.own) {
        if done.contains(&path) {
            continue;
        }
        if is_ours(&text) {
            let _ = fs::remove_file(&path);
        } else if value(&text, store::KEY_PROGRAM).is_some() {
            put(&path, &unmark(&text));
        }
    }
}

pub fn sync_menu() {
    let pinned = favor_config::Settings::load(&favor_config::favor_root()).dock.pinned;
    arrange(&Menu::of_the_person(), &Choices::load(), &pinned);
}

/// The command line of an entry with files (paths or addresses) in the place of its field code.
pub fn command_line(app: &App, files: &[String]) -> Option<Vec<String>> {
    let exec = value(&app.text, "Exec")?;
    let code = field_code(exec);
    if files.is_empty() || code.is_empty() {
        let (program, args) = favor_fileops::apps::expand_exec_standalone(exec)?;
        return Some(std::iter::once(program).chain(args).collect());
    }
    // The code survives the splitting under a name no program uses.
    const HERE: &str = "\u{1}files";
    let (program, args) = favor_fileops::apps::expand_exec_standalone(&exec.replacen(code, HERE, 1))?;
    let take = if matches!(code, "%f" | "%u") { 1 } else { files.len() };
    let args = args.into_iter().flat_map(|a| if a == HERE { files[..take].to_vec() } else { vec![a] });
    Some(std::iter::once(program).chain(args).collect())
}

/// The program's own command in a menu entry: `gimp` of `favor-box run ubuntu --as-user -- gimp %U`.
fn command_of(app: &App) -> Option<String> {
    let exec = value(&app.text, "Exec")?;
    let exec = exec.split_once(" --as-user -- ").map_or(exec, |(_, e)| e);
    let first = exec.split_whitespace().next()?.trim_matches('"');
    Some(first.rsplit('/').next()?.to_string())
}

// ---------------------------------------------------------------------------------------------
// Programs, as a person sees them

/// What one answer decides: the commands of a package and the program's menu entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Program {
    /// `python3` or, with a menu entry, its key.
    pub id: String,
    pub title: String,
    pub icon: String,
    pub commands: Vec<String>,
    pub app: Option<String>,
    pub places: Vec<String>,
    /// None: the question is still to come.
    pub chosen: Option<String>,
}

pub fn programs(table: &Table, groups: &[AppGroup], choices: &Choices) -> Vec<Program> {
    // Commands of one package belong together, over all places.
    let names: Vec<&String> = table.iter().filter(|(_, v)| contested(v)).map(|(n, _)| n).collect();
    let mut part: Vec<usize> = (0..names.len()).collect();
    fn root(part: &mut [usize], mut i: usize) -> usize {
        while part[i] != i {
            part[i] = part[part[i]];
            i = part[i];
        }
        i
    }
    let mut first: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for (i, n) in names.iter().enumerate() {
        for v in table[*n].iter().filter(|v| v.own && !v.package.is_empty()) {
            let j = *first.entry((v.place.as_str(), v.package.as_str())).or_insert(i);
            let (a, b) = (root(&mut part, i), root(&mut part, j));
            part[a.max(b)] = a.min(b);
        }
    }
    let mut sets: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for i in 0..names.len() {
        let r = root(&mut part, i);
        sets.entry(r).or_default().push(names[i].clone());
    }
    let mut out: Vec<Program> = vec![];
    for commands in sets.into_values() {
        // The command named as the package speaks for all of them, else the shortest.
        let packages: BTreeSet<&str> = commands.iter().flat_map(|c| &table[c]).map(|v| v.package.as_str()).filter(|p| !p.is_empty()).collect();
        let lead = commands
            .iter()
            .find(|c| packages.contains(c.as_str()))
            .or_else(|| commands.iter().min_by_key(|c| (c.len(), c.to_string())))
            .cloned()
            .unwrap_or_default();
        let mut places: Vec<String> = commands.iter().flat_map(|c| own_places(&table[c])).map(str::to_string).collect();
        places.sort_by_key(|p| place_order(p));
        places.dedup();
        // People know what they have installed: `dosfstools` rather than `fatlabel`.
        let title = if packages.len() == 1 { packages.iter().next().unwrap_or(&"").to_string() } else { lead.clone() };
        out.push(Program { chosen: command_choice(table, choices, &lead), id: title.clone(), title, commands, places, ..Default::default() });
    }
    for g in groups {
        let runs: Vec<String> = g.apps.iter().filter_map(command_of).collect();
        let at = out.iter().position(|p| p.app.is_none() && p.commands.iter().any(|c| runs.contains(c)));
        let mut p = at.map(|i| out.remove(i)).unwrap_or_default();
        let answered = p.commands.is_empty() || p.chosen.is_some();
        p.chosen = g.chosen(choices).filter(|_| answered).map(|a| a.place.clone());
        p.id = g.key.clone();
        p.title = g.apps[0].name.clone();
        p.icon = value(&g.apps[0].text, "Icon").unwrap_or_default().into();
        p.app = Some(g.key.clone());
        p.places.extend(g.places().into_iter().map(str::to_string));
        p.places.sort_by_key(|p| place_order(p));
        p.places.dedup();
        out.push(p);
    }
    out.sort_by_key(|p| p.title.to_lowercase());
    out
}

/// The answer for command `name`, while it holds.
pub fn command_choice(table: &Table, choices: &Choices, name: &str) -> Option<String> {
    let v = table.get(name)?;
    let c = choices.commands.get(name)?;
    // One that only came along may be chosen as well, by name.
    let mut places = own_places(v);
    if let Some(x) = v.iter().find(|x| x.place == c.place && !x.own) {
        places.push(&x.place);
    }
    c.valid(&places).map(str::to_string)
}

/// Remembers `place` for the program (None: ask again). Parts the place does not have keep
/// their own answer.
pub fn decide(p: &Program, place: Option<&str>, table: &Table, groups: &[AppGroup], choices: &mut Choices) {
    for c in &p.commands {
        let v = table.get(c).map(Vec::as_slice).unwrap_or_default();
        match place {
            None => {
                choices.commands.remove(c);
            }
            Some(place) if v.iter().any(|v| v.place == place) => {
                let mut among: Vec<String> = own_places(v).into_iter().map(str::to_string).collect();
                if !among.iter().any(|a| a == place) {
                    among.push(place.into());
                }
                choices.commands.insert(c.clone(), Choice { place: place.into(), among });
            }
            Some(_) => {}
        }
    }
    let Some(g) = p.app.as_ref().and_then(|k| groups.iter().find(|g| g.key == *k)) else { return };
    match place {
        None => {
            choices.apps.remove(&g.key);
        }
        Some(place) if g.at(place).is_some() => {
            let among = g.places().into_iter().map(str::to_string).collect();
            choices.apps.insert(g.key.clone(), Choice { place: place.into(), among });
        }
        Some(_) => {}
    }
}

/// `mimeapps.list` after another version of a program was chosen: files that opened with one
/// version open with the chosen one.
pub fn move_defaults(text: &str, g: &AppGroup, to: &App) -> String {
    let olds: Vec<String> = g.apps.iter().filter(|a| a.id != to.id).map(|a| format!("{}.desktop", a.id)).collect();
    let new = format!("{}.desktop", to.id);
    let mut out = String::with_capacity(text.len());
    for l in text.lines() {
        match l.split_once('=') {
            Some((k, v)) if olds.iter().any(|o| v.split(';').any(|x| x.trim() == o)) => {
                let mut ids: Vec<&str> = vec![];
                for x in v.split(';').map(str::trim).filter(|x| !x.is_empty()) {
                    let x = if olds.iter().any(|o| o == x) { new.as_str() } else { x };
                    if !ids.contains(&x) {
                        ids.push(x);
                    }
                }
                out.push_str(&format!("{k}={};", ids.join(";")));
            }
            _ => out.push_str(l),
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(place: &str, package: &str, own: bool) -> Variant {
        Variant { place: place.into(), package: package.into(), own }
    }

    fn box_with(boxes: &Path, place: &str, list: &[(&str, &str, bool)]) {
        note(&boxes.join(place), &list.iter().map(|(n, p, own)| (n.to_string(), v(place, p, *own))).collect());
    }

    fn shim(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap_or_default()
    }

    #[test]
    fn commands_of_several_places() {
        let t = tempfile::tempdir().unwrap();
        let (boxes, bin) = (t.path(), t.path().join("bin"));
        let host = |c: &str| matches!(c, "git" | "perl" | "sudo");
        box_with(boxes, "ubuntu", &[("git", "git", true), ("mc", "mc", true), ("perl", "", false), ("sudo", "sudo", true), ("scp", "", false)]);
        box_with(boxes, "fedora", &[("mc", "mc", true), ("scp", "openssh", true), ("lone", "lone", true)]);
        rebuild(boxes, &bin, &host);
        // FavorOS has git too: before its own one, and only that.
        assert!(shim(boxes.join("bin-first/git")).ends_with("pick system git \"$@\"\n"));
        assert!(!bin.join("git").exists());
        assert!(!boxes.join("bin-first/perl").exists() && !boxes.join("bin-first/sudo").exists());
        assert!(shim(bin.join("mc")).contains("favor-box pick fedora mc"));
        assert!(shim(bin.join("lone")).contains("favor-box exec fedora lone"));
        // Installed goes before what only came along.
        assert!(shim(bin.join("scp")).contains("pick fedora scp"));
        let tab = table(boxes, &host);
        assert!(contested(&tab["mc"]) && contested(&tab["git"]) && !contested(&tab["scp"]) && !tab.contains_key("perl"));
        // Gone from one box: no choice any more, and nothing left behind.
        box_with(boxes, "ubuntu", &[("mc", "mc", true)]);
        fs::remove_dir_all(boxes.join("fedora")).unwrap();
        rebuild(boxes, &bin, &host);
        assert!(shim(bin.join("mc")).contains("favor-box exec ubuntu mc"));
        assert!(!boxes.join("bin-first/git").exists() && !bin.join("lone").exists());
    }

    #[test]
    fn the_version_in_use_stays_until_chosen() {
        let t = tempfile::tempdir().unwrap();
        let (boxes, bin) = (t.path(), t.path().join("bin"));
        // A box from before the notes.
        fs::create_dir_all(boxes.join("ubuntu")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("mc"), "#!/bin/sh\n# favor-box: ubuntu\nexec /usr/bin/favor-box exec ubuntu mc \"$@\"\n").unwrap();
        fs::write(bin.join("mine"), "#!/bin/sh\n").unwrap();
        box_with(boxes, "arch", &[("mc", "mc", true)]);
        rebuild(boxes, &bin, &|_| false);
        assert!(shim(bin.join("mc")).contains("pick ubuntu mc"));
        assert!(bin.join("mine").exists());
    }

    #[test]
    fn one_answer_for_a_package() {
        let mut t = Table::new();
        for c in ["python3", "pip3"] {
            t.insert(c.into(), vec![v("ubuntu", "python3", true), v("fedora", "python3", true)]);
        }
        t.insert("idle3".into(), vec![v("ubuntu", "python3", true), v("fedora", "idle", true)]);
        t.insert("mc".into(), vec![v("ubuntu", "mc", true), v("arch", "mc", true)]);
        t.insert("ssh".into(), vec![v("ubuntu", "", false), v("arch", "openssh", true)]);
        let mut c = Choices::default();
        let p = programs(&t, &[], &c);
        assert_eq!(p.iter().map(|p| (p.title.as_str(), p.commands.len(), p.chosen.is_some())).collect::<Vec<_>>(), [("mc", 1, false), ("python3", 3, false)]);
        decide(&p[1], Some("fedora"), &t, &[], &mut c);
        assert_eq!(command_choice(&t, &c, "pip3").as_deref(), Some("fedora"));
        assert_eq!(command_choice(&t, &c, "mc"), None);
        assert_eq!(programs(&t, &[], &c)[1].chosen.as_deref(), Some("fedora"));
        // Installed in one more place: asked again.
        t.get_mut("pip3").unwrap().push(v("arch", "python-pip", true));
        assert_eq!(command_choice(&t, &c, "pip3"), None);
        decide(&p[1], None, &t, &[], &mut c);
        assert!(c.commands.is_empty());
        // By name also one that only came along.
        let ssh = Program { commands: vec!["ssh".into()], ..Default::default() };
        decide(&ssh, Some("ubuntu"), &t, &[], &mut c);
        assert_eq!(command_choice(&t, &c, "ssh").as_deref(), Some("ubuntu"));
    }

    const GIMP: &str = "[Desktop Entry]\nX-FavorBox=BOX\nType=Application\nName=GIMP\nExec=favor-box run BOX --as-user -- gimp-3.0 %U\nIcon=gimp\n\n[Desktop Action new]\nName=New\nExec=favor-box run BOX --as-user -- gimp-3.0 --new\n";

    fn menu(t: &Path) -> Menu {
        let m = Menu { own: t.join("own"), others: vec![(FLATPAK, t.join("flatpak")), (SYSTEM, t.join("system"))] };
        for d in [&m.own, &m.others[0].1, &m.others[1].1] {
            fs::create_dir_all(d).unwrap();
        }
        for b in ["ubuntu", "arch"] {
            fs::write(m.own.join(format!("favorbox-{b}-gimp.desktop")), GIMP.replace("BOX", b)).unwrap();
        }
        fs::write(m.others[0].1.join("org.gimp.GIMP.desktop"), "[Desktop Entry]\nType=Application\nName=GIMP\nDBusActivatable=true\nExec=flatpak run --command=gimp org.gimp.GIMP @@u %U @@\n").unwrap();
        m
    }

    #[test]
    fn one_entry_of_a_program_in_the_menu() {
        let t = tempfile::tempdir().unwrap();
        let m = menu(t.path());
        // A calculator of another make has the same name and is another program.
        fs::write(m.others[1].1.join("org.gnome.Calculator.desktop"), "[Desktop Entry]\nType=Application\nName=Calculator\nExec=gnome-calculator\n").unwrap();
        fs::write(m.own.join("favorbox-arch-mate-calc.desktop"), "[Desktop Entry]\nX-FavorBox=arch\nType=Application\nName=Calculator\nExec=x\n").unwrap();
        let g = groups(&m);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].key.as_str(), g[0].places()), ("gimp", vec![FLATPAK, "ubuntu", "arch"]));

        let read = |f: &str| fs::read_to_string(m.own.join(f)).unwrap_or_default();
        let shown = |f: &str| export::in_menu(&read(f));
        let mut c = Choices::default();
        arrange(&m, &c, &["favorbox-ubuntu-gimp".into()]);
        // The one in the dock stays, and asks.
        assert!(shown("favorbox-ubuntu-gimp.desktop") && !shown("favorbox-arch-gimp.desktop") && !shown("org.gimp.GIMP.desktop"));
        let u = read("favorbox-ubuntu-gimp.desktop");
        assert!(u.contains("\nExec=favor-box ask-app gimp ubuntu %U -- favor-box run ubuntu --as-user -- gimp-3.0 %U\n"));
        assert!(u.contains("\nExec=favor-box ask-app gimp ubuntu -- favor-box run ubuntu --as-user -- gimp-3.0 --new\n"));
        assert!(u.contains("X-FavorVersions=flatpak;ubuntu;arch;\n"));
        assert!(!read("org.gimp.GIMP.desktop").contains("DBusActivatable"));
        assert_eq!(unmark(&u), GIMP.replace("BOX", "ubuntu"));

        let p = programs(&Table::new(), &g, &c);
        decide(&p[0], Some(FLATPAK), &Table::new(), &g, &mut c);
        arrange(&m, &c, &["favorbox-ubuntu-gimp".into()]);
        assert!(shown("org.gimp.GIMP.desktop") && !shown("favorbox-ubuntu-gimp.desktop"));
        assert!(read("org.gimp.GIMP.desktop").contains("\nExec=flatpak run --command=gimp org.gimp.GIMP @@u %U @@\n"));
        // Nothing changes when nothing has changed.
        assert_eq!(groups(&m), g);

        // Only one left: as if there had never been others.
        fs::remove_file(m.others[0].1.join("org.gimp.GIMP.desktop")).unwrap();
        fs::remove_file(m.own.join("favorbox-arch-gimp.desktop")).unwrap();
        arrange(&m, &c, &[]);
        assert_eq!(read("favorbox-ubuntu-gimp.desktop"), GIMP.replace("BOX", "ubuntu"));
        assert!(!m.own.join("org.gimp.GIMP.desktop").exists());
    }

    #[test]
    fn a_program_is_its_commands_and_its_entry() {
        let t = tempfile::tempdir().unwrap();
        let g = groups(&menu(t.path()));
        let mut tab = Table::new();
        for c in ["gimp-3.0", "gimptool"] {
            tab.insert(c.into(), vec![v("ubuntu", "gimp", true), v("arch", "gimp", true)]);
        }
        let mut c = Choices::default();
        let p = programs(&tab, &g, &c);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].title.as_str(), p[0].commands.len(), p[0].places.len()), ("GIMP", 2, 3));
        decide(&p[0], Some("arch"), &tab, &g, &mut c);
        assert_eq!(command_choice(&tab, &c, "gimptool").as_deref(), Some("arch"));
        assert_eq!(programs(&tab, &g, &c)[0].chosen.as_deref(), Some("arch"));
        let list = "[Default Applications]\nimage/png=org.gimp.GIMP.desktop;x.desktop;favorbox-ubuntu-gimp.desktop;\ntext/plain=x.desktop\n";
        assert_eq!(
            move_defaults(list, &g[0], g[0].at("arch").unwrap()),
            "[Default Applications]\nimage/png=favorbox-arch-gimp.desktop;x.desktop;\ntext/plain=x.desktop\n"
        );
    }

    #[test]
    fn files_go_to_the_chosen_version() {
        let t = tempfile::tempdir().unwrap();
        let g = groups(&menu(t.path()));
        let files = ["/home/a b.png".to_string(), "/x.png".to_string()];
        let line = command_line(g[0].at("arch").unwrap(), &files).unwrap();
        assert_eq!(line, ["favor-box", "run", "arch", "--as-user", "--", "gimp-3.0", "/home/a b.png", "/x.png"]);
        assert_eq!(command_line(g[0].at("arch").unwrap(), &[]).unwrap().len(), 6);
    }

    #[test]
    fn short_names_of_programs() {
        assert_eq!(short_id("org.gimp.GIMP"), "gimp");
        assert_eq!(short_id("org.telegram.desktop"), "telegram");
        assert_eq!(short_id("vlc"), "vlc");
    }
}
