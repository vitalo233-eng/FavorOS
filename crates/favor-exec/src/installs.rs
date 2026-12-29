//! What an installer added to `C:\` and the registry, and how to take it back.
//!
//! `watch` runs beside the installer and writes a record; `plan` compares the record with what is
//! there now; `undo` carries the plan out. Only what the installer created and nobody touched
//! since is taken: folders and files go to the Trash, registry keys are saved to a `.reg` first.
//! Anything new, changed, shared with another program or in doubt stays.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use favor_fileops::fsops;
use favor_fileops::trust::Store;
use favor_fileops::winreg::{self, Data, Key};
use favor_sysroot::WinSysroot;
use serde::{Deserialize, Serialize};

/// Marks the processes an installer starts.
pub const MARK: &str = "FAVOR_INSTALL_ID";
/// An installer left open longer than this is not recorded.
const LONGEST: Duration = Duration::from_secs(6 * 3600);
/// The Windows layer writes the registry to the disk at least this often.
const SAVED_IN: Duration = Duration::from_secs(35);
/// A folder with more files is not recorded.
const MOST_FILES: usize = 400_000;

const UNINSTALL: &str = "\\currentversion\\uninstall\\";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Hive {
    Machine,
    User,
}

impl Hive {
    const ALL: [Self; 2] = [Self::Machine, Self::User];

    fn file(self) -> &'static str {
        match self {
            Self::Machine => "system.reg",
            Self::User => "user.reg",
        }
    }

    fn root(self) -> &'static str {
        match self {
            Self::Machine => "HKEY_LOCAL_MACHINE",
            Self::User => "HKEY_CURRENT_USER",
        }
    }
}

/// One file: its size and the time of its last change. A link has its target's length.
type Mark = (u64, i64, i64);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// By the path below the folder.
    files: BTreeMap<PathBuf, Mark>,
    dirs: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
    tree: Tree,
}

/// A key the installer added values to; its values by name with a fingerprint of the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct KeyMark {
    hive: Hive,
    name: String,
    /// The key itself is new, not only these values in it.
    new: bool,
    values: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// The name in the list of programs, or of the installer.
    pub title: String,
    /// Seconds since 1970.
    pub at: u64,
    /// Another installer ran at the same time: who added what is not known.
    pub mixed: bool,
    /// The name of the key in the list of programs.
    pub uninstall: Option<String>,
    /// Installed by Windows Installer (.msi), which has to take it back itself.
    msi: bool,
    pub folders: Vec<Folder>,
    links: Vec<(PathBuf, Mark)>,
    keys: Vec<KeyMark>,
}

fn mark(m: &fs::Metadata) -> Mark {
    (m.size(), m.mtime(), m.mtime_nsec())
}

/// `None`: too large, or a part could not be read.
fn tree(dir: &Path) -> Option<Tree> {
    let mut t = Tree::default();
    let mut left = vec![PathBuf::new()];
    while let Some(rel) = left.pop() {
        for e in fs::read_dir(dir.join(&rel)).ok()? {
            let e = e.ok()?;
            let p = rel.join(e.file_name());
            let m = e.metadata().ok()?;
            if m.is_dir() {
                t.dirs.insert(p.clone());
                left.push(p);
            } else {
                t.files.insert(p, mark(&m));
                if t.files.len() > MOST_FILES {
                    return None;
                }
            }
        }
    }
    Some(t)
}

/// The same in every version of the system, unlike the hashes of the standard library.
fn fingerprint(d: &Data) -> u64 {
    let text = match d {
        Data::Text(t) => format!("t{t}"),
        Data::Dword(n) => format!("d{n}"),
        Data::Other(o) => format!("o{o}"),
    };
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// The registry of the machine and of the user, in the format of the files of the Windows layer.
pub struct Hives([String; 2]);

impl Hives {
    fn on_disk(sysroot: &WinSysroot) -> Option<Self> {
        let read = |h: Hive| fs::read(sysroot.wine_prefix().join(h.file())).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        Some(Self([read(Hive::Machine)?, read(Hive::User)?]))
    }

    /// Before an installer, which must not wait: what is not on the disk yet has an older time.
    fn at_once(sysroot: &WinSysroot) -> Option<Self> {
        let live = layer_runs().then(|| crate::shell_menu::live_registry(sysroot)).flatten();
        live.map(|(m, u)| Self([m, u])).or_else(|| Self::on_disk(sysroot))
    }

    /// As it is now.
    pub fn now(sysroot: &WinSysroot) -> Option<Self> {
        if layer_runs() {
            if let Some((m, u)) = crate::shell_menu::live_registry(sysroot) {
                return Some(Self([m, u]));
            }
            std::thread::sleep(SAVED_IN);
        }
        Self::on_disk(sysroot)
    }

    fn text(&self, hive: Hive) -> &str {
        &self.0[hive as usize]
    }
}

fn subfolders(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

/// A child by its name in any case, as on Windows.
fn child(dir: &Path, name: &str) -> Option<PathBuf> {
    subfolders(dir).into_iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)))
}

/// Folders of parts that many programs share, whoever brought them.
fn is_shared(name: &str) -> bool {
    let n = name.to_lowercase();
    ["microsoft", "windows", "dotnet", "msbuild", "reference assemblies", "common files", "internet explorer", "nvidia", "package cache", "packages", "temp", "favoros"].iter().any(|s| n.starts_with(s))
}

/// Where installers make the folder of a program: every folder there that could be one.
fn places(sysroot: &WinSysroot) -> BTreeSet<PathBuf> {
    let c = sysroot.drive_c();
    let mut out = BTreeSet::new();
    let own = |p: &PathBuf| !is_shared(&p.file_name().unwrap_or_default().to_string_lossy());
    for name in ["Program Files", "Program Files (x86)"] {
        let Some(pf) = child(&c, name) else { continue };
        for d in subfolders(&pf).into_iter().filter(own) {
            // `Vendor\Program`
            out.extend(subfolders(&d));
            out.insert(d);
        }
        if let Some(common) = child(&pf, "Common Files") {
            out.extend(subfolders(&common).into_iter().filter(own));
        }
    }
    let top = ["program files", "program files (x86)", "programdata", "users", "windows", "$recycle.bin"];
    out.extend(subfolders(&c).into_iter().filter(|p| own(p) && !top.contains(&p.file_name().unwrap_or_default().to_string_lossy().to_lowercase().as_str())));
    if let Some(d) = child(&c, "ProgramData") {
        out.extend(subfolders(&d).into_iter().filter(own));
    }
    for user in child(&c, "Users").map(|u| subfolders(&u)).unwrap_or_default() {
        let Some(data) = child(&user, "AppData") else { continue };
        let local = child(&data, "Local");
        for d in [local.as_ref().and_then(|l| child(l, "Programs")), local, child(&data, "Roaming")].into_iter().flatten() {
            out.extend(subfolders(&d).into_iter().filter(|p| own(p) && !p.ends_with("Programs")));
        }
    }
    out
}

fn links(sysroot: &WinSysroot) -> Vec<PathBuf> {
    let mut v: Vec<_> = sysroot.scan_start_menu().into_iter().map(|e| e.path).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))).collect();
    v.sort();
    v.dedup();
    v
}

/// What was there before the installer.
struct Before {
    /// 100 ns since 1601.
    time: u64,
    clock: SystemTime,
    places: BTreeSet<PathBuf>,
    links: HashSet<PathBuf>,
    /// Names of keys in small letters, with every key above them.
    keys: HashSet<(Hive, String)>,
    values: HashSet<(Hive, String, String)>,
}

fn windows_time(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000)
}

impl Before {
    fn take(sysroot: &WinSysroot, hives: &Hives) -> Self {
        let clock = SystemTime::now();
        let mut b = Self {
            time: windows_time(clock),
            clock,
            places: places(sysroot),
            links: links(sysroot).into_iter().collect(),
            keys: HashSet::new(),
            values: HashSet::new(),
        };
        for hive in Hive::ALL {
            for k in winreg::parse(hives.text(hive), &|_| true) {
                let name = k.name.to_lowercase();
                for (v, _) in &k.values {
                    b.values.insert((hive, name.clone(), v.to_lowercase()));
                }
                let mut n = name.as_str();
                while b.keys.insert((hive, n.to_string())) {
                    let Some((up, _)) = n.rsplit_once('\\') else { break };
                    n = up;
                }
            }
        }
        b
    }
}

/// Does `text` (in small letters) name `root` (`c:\program files\app`) or something in it?
fn names(text: &str, root: &str) -> bool {
    text.match_indices(root).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        !before.is_some_and(char::is_alphanumeric) && matches!(text[i + root.len()..].chars().next(), None | Some('\\' | '/' | '"' | ';' | ',' | '\n'))
    })
}

fn data_names(d: &Data, root: &str) -> bool {
    matches!(d, Data::Text(t) if names(&t.to_lowercase(), root))
}

fn win_lower(sysroot: &WinSysroot, p: &Path) -> Option<String> {
    sysroot.linux_to_win(p).map(|w| w.trim_end_matches('\\').to_lowercase()).filter(|w| w.len() > 3)
}

fn link_target(sysroot: &WinSysroot, link: &Path) -> Option<PathBuf> {
    let l = favor_sysroot::parse_lnk(&fs::read(link).ok()?)?;
    sysroot.resolve_lnk_target(link, &l)
}

fn uninstall_name(key: &str) -> Option<&str> {
    let at = key.to_lowercase().find(UNINSTALL)? + UNINSTALL.len();
    key.get(at..).filter(|n| !n.is_empty() && !n.contains('\\'))
}

/// The parts of the registry that belong to one installation.
fn keep_out(name: &str) -> bool {
    // The books of Windows Installer: it takes them back itself.
    name.contains("\\currentversion\\installer\\") || name.starts_with("software\\classes\\installer\\") || name.starts_with("volatile environment")
}

/// The key that stands for `name`: the highest new one above it that is about the same thing.
fn topmost(before: &Before, hive: Hive, name: &str) -> String {
    let parts: Vec<&str> = name.split('\\').collect();
    let low: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let at = |i: usize| low.get(i).map_or("", String::as_str);
    let mut base = usize::from(at(0) == "software");
    if at(base) == "wow6432node" {
        base += 1;
    }
    // How many parts a name needs at least to be about one thing.
    let least = match at(base) {
        "classes" => {
            let b = base + 1 + usize::from(at(base + 1) == "wow6432node");
            match at(b) {
                "clsid" | "interface" | "typelib" | "appid" | "applications" => b + 2,
                "*" | "directory" | "folder" | "drive" | "allfilesystemobjects" | "local settings" | "systemfileassociations" | "protocols" | "mime" => parts.len(),
                _ => b + 1,
            }
        }
        "microsoft" | "policies" | "clients" | "registeredapplications" => parts.len(),
        _ if base == 0 => match at(2) {
            "services" => 4,
            _ => parts.len(),
        },
        _ => base + 1,
    };
    let mut n = parts.len();
    while n > least && !before.keys.contains(&(hive, low[..n - 1].join("\\"))) {
        n -= 1;
    }
    parts[..n].join("\\")
}

/// Everything new since `before`; `None` when no folder of a program was added.
fn compare(sysroot: &WinSysroot, before: &Before, hives: &Hives, id: &str, name: &str) -> Option<Record> {
    let mut new_values: Vec<(Hive, Key, bool)> = Vec::new();
    for hive in Hive::ALL {
        for mut k in winreg::parse(hives.text(hive), &|n| !keep_out(n)) {
            if k.time < before.time {
                continue;
            }
            let low = k.name.to_lowercase();
            let new = !before.keys.contains(&(hive, low.clone()));
            k.values.retain(|(v, _)| new || !before.values.contains(&(hive, low.clone(), v.to_lowercase())));
            if new || !k.values.is_empty() {
                new_values.push((hive, k, new));
            }
        }
    }
    let mut found: BTreeSet<PathBuf> = places(sysroot).difference(&before.places).cloned().collect();
    let entries: Vec<&Key> = new_values.iter().filter(|(_, k, new)| *new && uninstall_name(&k.name).is_some() && k.text("DisplayName").is_some()).map(|(_, k, _)| k).collect();
    // A folder the person chose, on any drive, if it was made just now.
    for e in &entries {
        let Some(p) = e.text("InstallLocation").and_then(|l| sysroot.win_to_linux(l.trim().trim_matches('"').trim_end_matches('\\')).ok()) else { continue };
        let made_now = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && m.created().is_ok_and(|t| t >= before.clock));
        let depth = win_lower(sysroot, &p).map_or(0, |w| w.split('\\').count());
        if depth >= 2 && made_now(&p) && !is_shared(&p.file_name().unwrap_or_default().to_string_lossy()) && !win_lower(sysroot, &p).is_some_and(|w| names(&w, "c:\\windows")) {
            found.insert(fs::canonicalize(&p).unwrap_or(p));
        }
    }
    let new_links: Vec<(PathBuf, Option<PathBuf>)> = links(sysroot).into_iter().filter(|l| !before.links.contains(l)).map(|l| (link_target(sysroot, &l), l)).map(|(t, l)| (l, t)).collect();
    let all = found.clone();
    found.retain(|p| !all.iter().any(|o| o != p && p.starts_with(o)));
    // Something else that ran may have made a folder: only one that the installation points to.
    found.retain(|p| {
        let Some(w) = win_lower(sysroot, p) else { return false };
        new_links.iter().any(|(_, t)| t.as_ref().is_some_and(|t| t.starts_with(p))) || new_values.iter().any(|(_, k, _)| k.values.iter().any(|(_, d)| data_names(d, &w)))
    });
    let folders: Vec<Folder> = found.into_iter().filter_map(|path| tree(&path).map(|tree| Folder { path, tree })).collect();
    if folders.is_empty() {
        return None;
    }
    let roots: Vec<String> = folders.iter().filter_map(|f| win_lower(sysroot, &f.path)).collect();

    let mut tops: BTreeSet<(Hive, String)> = BTreeSet::new();
    let mut single: Vec<KeyMark> = Vec::new();
    let mut words: HashSet<String> = HashSet::new();
    // First by the folder, then by the classes found that way (`{…}` of a shell extension, the
    // name of a kind of file).
    for round in 0..2 {
        let known = words.clone();
        let ours = |d: &Data| match d {
            Data::Text(t) if round > 0 => known.contains(&t.to_lowercase()),
            d => roots.iter().any(|r| data_names(d, r)),
        };
        for (hive, k, new) in &new_values {
            let last = k.name.rsplit('\\').next().unwrap_or_default().to_lowercase();
            let hit: Vec<&(String, Data)> = k.values.iter().filter(|(n, d)| ours(d) || roots.iter().any(|r| round == 0 && names(&n.to_lowercase(), r)) || (round > 0 && known.contains(&n.to_lowercase()))).collect();
            if *new {
                if !hit.is_empty() || (round > 0 && last.starts_with('{') && known.contains(&last)) {
                    let top = topmost(before, *hive, &k.name);
                    let low = top.to_lowercase();
                    if let Some(rest) = low.strip_prefix("software\\classes\\") {
                        let word = rest.trim_start_matches("wow6432node\\").trim_start_matches("clsid\\");
                        if !word.contains('\\') && word.len() > 3 {
                            words.insert(word.to_string());
                        }
                    }
                    tops.insert((*hive, top));
                }
            } else if !hit.is_empty() {
                let values: BTreeMap<_, _> = hit.iter().map(|(n, d)| (n.clone(), fingerprint(d))).collect();
                match single.iter_mut().find(|s| s.hive == *hive && s.name == k.name) {
                    Some(s) => s.values.extend(values),
                    None => single.push(KeyMark { hive: *hive, name: k.name.clone(), new: false, values }),
                }
            }
        }
    }
    let entry = entries.iter().find(|e| e.values.iter().any(|(_, d)| roots.iter().any(|r| data_names(d, r)))).or(if entries.len() == 1 { entries.first() } else { None });
    if let Some(e) = entry {
        for (hive, k, _) in new_values.iter().filter(|(_, k, _)| k.name == e.name) {
            tops.insert((*hive, k.name.clone()));
        }
    }
    let below = |k: &str, top: &str| k.eq_ignore_ascii_case(top) || (k.len() > top.len() && k.to_lowercase().starts_with(&format!("{}\\", top.to_lowercase())));
    let mut keys = single;
    for (hive, k, _) in new_values.iter().filter(|(h, k, new)| *new && tops.iter().any(|(th, t)| th == h && below(&k.name, t))) {
        keys.push(KeyMark { hive: *hive, name: k.name.clone(), new: true, values: k.values.iter().map(|(n, d)| (n.clone(), fingerprint(d))).collect() });
    }
    let links = new_links
        .into_iter()
        .filter(|(_, t)| t.as_ref().is_some_and(|t| folders.iter().any(|f| t.starts_with(&f.path))))
        .filter_map(|(l, _)| fs::symlink_metadata(&l).ok().map(|m| (l, mark(&m))))
        .collect();
    Some(Record {
        id: id.into(),
        title: entry.and_then(|e| e.text("DisplayName")).unwrap_or(name).trim().to_string(),
        at: before.clock.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        mixed: false,
        uninstall: entry.and_then(|e| uninstall_name(&e.name)).map(str::to_string),
        msi: entry.is_some_and(|e| e.get("WindowsInstaller") == Some(&Data::Dword(1))),
        folders,
        links,
        keys,
    })
}

// ---------- records on the disk ----------

fn dir_of(store: &Store) -> PathBuf {
    store.own.join("win-installs")
}

/// Newest first.
pub fn records(store: &Store) -> Vec<Record> {
    let mut v: Vec<Record> = fs::read_dir(dir_of(store))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by(|a, b| (b.at, &b.id).cmp(&(a.at, &a.id)));
    v
}

fn save(store: &Store, r: &Record) -> io::Result<()> {
    let to = dir_of(store).join(format!("{}.json", r.id));
    let part = to.with_extension("part");
    fs::write(&part, serde_json::to_vec(r).map_err(io::Error::other)?)?;
    fs::rename(part, to)
}

fn forget(store: &Store, r: &Record) {
    let _ = fs::remove_file(dir_of(store).join(format!("{}.json", r.id)));
}

// ---------- beside the installer ----------

/// Is the Windows layer running? If not, its files of the registry are up to date.
fn layer_runs() -> bool {
    processes().any(|p| fs::read_to_string(p.join("comm")).is_ok_and(|c| c.starts_with("wineserver")))
}

fn processes() -> impl Iterator<Item = PathBuf> {
    fs::read_dir("/proc").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().bytes().all(|b| b.is_ascii_digit())))
}

/// Processes of the installer that still work. Parts of the Windows layer do not count, nor does
/// the program itself, which an installer often starts at its end.
fn installer_runs(sysroot: &WinSysroot, before: &Before, id: &str) -> bool {
    const LAYER: [&str; 11] = ["wineserver", "wineserver64", "services", "explorer", "winedevice", "plugplay", "svchost", "rpcss", "tabtip", "conhost", "favor-win"];
    let mark = format!("{MARK}={id}");
    let mut new: Option<Vec<String>> = None;
    for p in processes() {
        if !fs::read(p.join("environ")).is_ok_and(|e| e.split(|b| *b == 0).any(|v| v == mark.as_bytes())) {
            continue;
        }
        let line = fs::read(p.join("cmdline")).unwrap_or_default();
        let exe = String::from_utf8_lossy(line.split(|b| *b == 0).next().unwrap_or_default()).to_lowercase();
        let name = exe.split(".exe").next().unwrap_or_default().rsplit(['\\', '/']).next().unwrap_or_default();
        if exe.is_empty() || LAYER.contains(&name) {
            continue;
        }
        let new = new.get_or_insert_with(|| places(sysroot).difference(&before.places).filter_map(|p| win_lower(sysroot, p)).collect());
        // The whole command line may be here: only its beginning is the program.
        if !new.iter().any(|r| exe.trim_start_matches('"').strip_prefix(r.as_str()).is_some_and(|e| e.starts_with('\\'))) {
            return true;
        }
    }
    false
}

/// `favor-win watch-install`: `ready` when the installer may start, `ended` after it has.
pub fn watch(sysroot: &WinSysroot, id: &str, name: &str, ready: impl FnOnce(), ended: impl Fn() -> bool) -> io::Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let store = Store::system();
    let dir = dir_of(&store);
    fs::create_dir_all(&dir)?;
    let (open, mixed) = (dir.join(format!("{id}.open")), dir.join(format!("{id}.mixed")));
    fs::write(&open, std::process::id().to_string())?;
    // Two at once: neither knows what the other one adds.
    for e in fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| *p != open && p.extension().is_some_and(|x| x == "open")) {
        let pid = fs::read_to_string(&e).unwrap_or_default();
        let alive = !pid.is_empty() && fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains("watch-install"));
        if alive {
            fs::write(e.with_extension("mixed"), "")?;
            fs::write(&mixed, "")?;
        } else {
            let _ = fs::remove_file(e);
        }
    }
    // A layer that has not run yet has no files; the times of the keys tell enough.
    let before = Before::take(sysroot, &Hives::at_once(sysroot).unwrap_or_else(|| Hives([String::new(), String::new()])));
    ready();
    let done = (|| {
        let end = Instant::now() + LONGEST;
        let mut quiet = 0;
        while quiet < 3 {
            if Instant::now() > end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(700));
            quiet = if ended() && !installer_runs(sysroot, &before, id) { quiet + 1 } else { 0 };
        }
        compare(sysroot, &before, &Hives::now(sysroot)?, id, name)
    })();
    let result = match done {
        Some(mut r) => {
            r.mixed = mixed.exists();
            save(&store, &r)
        }
        None => Ok(()),
    };
    let _ = fs::remove_file(open);
    let _ = fs::remove_file(mixed);
    result
}

/// Starts the watcher and waits until it has seen what is there. The installer never waits long
/// for it and starts without it too; the watcher sees its end when the returned value is dropped.
pub fn start_watching(id: &str, name: &str) -> Option<std::process::ChildStdin> {
    use std::io::Read;
    let me = std::env::current_exe().ok()?;
    // SAFETY: getuid is always safe.
    let mut c = if unsafe { libc::getuid() } == 0 {
        // Never a record of root's: the Trash and the registry belong to the person.
        (Path::new("/usr/bin/favor-box").exists() && crate::fixer::session_user_exists()).then_some(())?;
        let mut c = std::process::Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--"]).arg(me);
        c
    } else {
        std::process::Command::new(me)
    };
    let mut child = c.arg("watch-install").arg(format!("--id={id}")).arg(format!("--name={name}")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let (stdin, mut stdout) = (child.stdin.take()?, child.stdout.take()?);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(stdout.read(&mut [0; 1]).is_ok_and(|n| n == 1));
        let _ = child.wait();
    });
    rx.recv_timeout(Duration::from_secs(45)).ok().filter(|r| *r).map(|_| stdin)
}

pub fn new_id() -> String {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("{t}-{}", std::process::id())
}

// ---------- taking it back ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hindrance {
    /// Another installer ran at the same time.
    Mixed,
    /// This program uses the same folder.
    Shared(String),
    /// A program from the folder is running.
    Running,
    /// Nothing of it is left.
    Nothing,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Nothing in them was added or changed since: they go as a whole.
    pub whole: Vec<PathBuf>,
    /// The others: their untouched files, by the folder.
    pub parts: Vec<(PathBuf, Vec<PathBuf>)>,
    pub links: Vec<PathBuf>,
    /// Size of what goes.
    pub size: u64,
    pub files: usize,
    /// Files that stay: added or changed later.
    pub stays: Vec<PathBuf>,
    pub(crate) keys: Vec<(Hive, String)>,
    pub(crate) values: Vec<(Hive, String, String)>,
}

impl Plan {
    pub fn registry(&self) -> usize {
        self.keys.len() + self.values.len()
    }

    fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.parts.is_empty() && self.links.is_empty() && self.registry() == 0
    }
}

pub fn plan(sysroot: &WinSysroot, store: &Store, hives: &Hives, r: &Record) -> Result<Plan, Hindrance> {
    if r.mixed {
        return Err(Hindrance::Mixed);
    }
    let there: Vec<&Folder> = r.folders.iter().filter(|f| fs::symlink_metadata(&f.path).is_ok_and(|m| m.is_dir()) && fs::canonicalize(&f.path).is_ok_and(|c| Some(c) == fs::canonicalize(f.path.parent().unwrap_or(&f.path)).ok().map(|d| d.join(f.path.file_name().unwrap_or_default())))).collect();
    let roots: Vec<String> = r.folders.iter().filter_map(|f| win_lower(sysroot, &f.path)).collect();
    for o in records(store).iter().filter(|o| o.id != r.id) {
        if o.folders.iter().any(|a| there.iter().any(|b| a.path.exists() && (a.path.starts_with(&b.path) || b.path.starts_with(&a.path)))) {
            return Err(Hindrance::Shared(o.title.clone()));
        }
    }
    let recorded: BTreeMap<(Hive, String), &KeyMark> = r.keys.iter().map(|k| ((k.hive, k.name.to_lowercase()), k)).collect();
    let mut p = Plan::default();
    for hive in Hive::ALL {
        let now = winreg::parse(hives.text(hive), &|_| true);
        // Another program in the list of programs that lives in the folder.
        for k in now.iter().filter(|k| uninstall_name(&k.name).is_some() && !recorded.contains_key(&(hive, k.name.to_lowercase()))) {
            let same = r.uninstall.as_deref().is_some_and(|u| uninstall_name(&k.name).is_some_and(|n| n.eq_ignore_ascii_case(u)));
            if !same && !there.is_empty() && k.values.iter().any(|(_, d)| roots.iter().any(|w| data_names(d, w))) {
                return Err(Hindrance::Shared(k.text("DisplayName").or(uninstall_name(&k.name)).unwrap_or_default().to_string()));
            }
        }
        // From the deepest key up: one goes when all in it is as the installer left it.
        let mut order: Vec<&Key> = now.iter().collect();
        order.sort_by_key(|k| std::cmp::Reverse(k.name.matches('\\').count()));
        let mut gone: HashSet<String> = HashSet::new();
        let mut kept: HashSet<String> = HashSet::new();
        for k in order {
            let low = k.name.to_lowercase();
            let rec = recorded.get(&(hive, low.clone()));
            let untouched = |n: &String, d: &Data| rec.is_some_and(|r| r.values.get(n) == Some(&fingerprint(d)));
            let whole = rec.is_some_and(|r| r.new) && !kept.contains(&low) && k.values.iter().all(|(n, d)| untouched(n, d));
            if whole {
                gone.insert(low);
                p.keys.push((hive, k.name.clone()));
                continue;
            }
            let mut up = low.as_str();
            while let Some((u, _)) = up.rsplit_once('\\') {
                if !kept.insert(u.to_string()) {
                    break;
                }
                up = u;
            }
            p.values.extend(k.values.iter().filter(|(n, d)| untouched(n, d)).map(|(n, _)| (hive, k.name.clone(), n.clone())));
        }
        // With a key go the ones below it.
        p.keys.retain(|(h, n)| {
            let low = n.to_lowercase();
            *h != hive || !low.match_indices('\\').any(|(i, _)| gone.contains(&low[..i]))
        });
    }
    for f in there {
        let Some(now) = tree(&f.path) else {
            p.stays.push(f.path.clone());
            continue;
        };
        let (same, other): (Vec<_>, Vec<_>) = now.files.iter().partition(|(n, m)| f.tree.files.get(*n) == Some(*m));
        p.size += same.iter().map(|(_, m)| m.0).sum::<u64>();
        p.files += same.len();
        if other.is_empty() && now.dirs.is_subset(&f.tree.dirs) {
            p.whole.push(f.path.clone());
        } else {
            p.stays.extend(other.iter().map(|(n, _)| f.path.join(n)));
            if !same.is_empty() {
                p.parts.push((f.path.clone(), same.into_iter().map(|(n, _)| n.clone()).collect()));
            }
        }
    }
    p.links = r.links.iter().filter(|(l, m)| fs::symlink_metadata(l).is_ok_and(|n| mark(&n) == *m)).map(|(l, _)| l.clone()).collect();
    if p.is_empty() {
        return Err(Hindrance::Nothing);
    }
    if r.folders.iter().any(|f| in_use(&f.path)) {
        return Err(Hindrance::Running);
    }
    Ok(p)
}

/// Does a program run from this folder?
fn in_use(dir: &Path) -> bool {
    let start = format!("{}/", dir.display());
    processes().any(|p| fs::read(p.join("maps")).is_ok_and(|m| String::from_utf8_lossy(&m).lines().any(|l| l.split_once('/').is_some_and(|(_, f)| format!("/{f}").starts_with(&start)))))
}

/// The part of the registry that goes: the file that puts it back and the one that removes it.
fn registry_files(hives: &Hives, p: &Plan) -> Option<(String, String)> {
    const HEAD: &str = "Windows Registry Editor Version 5.00\r\n";
    let (mut back, mut away) = (HEAD.to_string(), HEAD.to_string());
    for hive in Hive::ALL {
        let mine: Vec<String> = p.keys.iter().filter(|k| k.0 == hive).map(|k| k.1.to_lowercase()).collect();
        let part: Vec<String> = p.values.iter().filter(|v| v.0 == hive).map(|v| v.1.to_lowercase()).collect();
        if mine.is_empty() && part.is_empty() {
            continue;
        }
        back.push_str(&winreg::export(hives.text(hive), hive.root(), &|n| part.iter().any(|k| k == n) || mine.iter().any(|k| n == k || n.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('\\')))));
    }
    for (hive, name) in &p.keys {
        away.push_str(&format!("\r\n[-{}\\{name}]\r\n", hive.root()));
    }
    for (hive, key, value) in &p.values {
        let value = if value.is_empty() { "@".to_string() } else { winreg::quoted(value) };
        away.push_str(&format!("\r\n[{}\\{key}]\r\n{value}=-\r\n", hive.root()));
    }
    // A name with a line break would become a command of its own.
    let odd = |s: &String| s.contains(['\r', '\n']);
    (!p.keys.iter().any(|k| odd(&k.1)) && !p.values.iter().any(|v| odd(&v.1) || odd(&v.2))).then_some((back, away))
}

fn write_reg(path: &Path, text: &str) -> io::Result<()> {
    let bytes: Vec<u8> = [0xFEFF].into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    fs::write(path, bytes)?;
    fs::File::open(path)?.sync_all()
}

/// Where the removed part of the registry is kept.
pub fn backup(sysroot: &WinSysroot, r: &Record) -> PathBuf {
    sysroot.drive_c().join("ProgramData/FavorOS/undo").join(format!("{}.reg", r.id))
}

fn remove_registry(sysroot: &WinSysroot, hives: &Hives, r: &Record, p: &Plan) -> io::Result<()> {
    if p.registry() == 0 {
        return Ok(());
    }
    let runtime = crate::planner::find_runtime_binary(sysroot).ok_or(io::ErrorKind::NotFound)?;
    let (back, away) = registry_files(hives, p).ok_or(io::ErrorKind::InvalidData)?;
    let to = backup(sysroot, r);
    fs::create_dir_all(to.parent().unwrap_or(Path::new("/")))?;
    write_reg(&to, &back)?;
    let list = to.with_extension("remove");
    write_reg(&list, &away)?;
    let name = sysroot.linux_to_win(&list).ok_or(io::ErrorKind::InvalidData)?;
    let s = crate::serial_bridge::wine(&runtime, &sysroot.wine_prefix()).args(["regedit", "/S", &name]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = fs::remove_file(&list);
    if s?.success() {
        Ok(())
    } else {
        Err(io::Error::other("regedit"))
    }
}

/// A name beside `dir` that is free.
fn beside(dir: &Path, what: &str) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    (1..).map(|n| dir.with_file_name(if n == 1 { format!("{name} ({what})") } else { format!("{name} ({what} {n})") })).find(|p| fs::symlink_metadata(p).is_err()).unwrap_or_default()
}

/// Moves files to the same places below another folder on the same disk.
fn move_files<'a>(from: &Path, to: &Path, files: impl Iterator<Item = &'a PathBuf>) -> io::Result<()> {
    for f in files {
        let t = to.join(f);
        fs::create_dir_all(t.parent().unwrap_or(to))?;
        fs::rename(from.join(f), t)?;
    }
    Ok(())
}

/// Folders of the installer that are empty now, from the deepest up.
fn drop_empty(f: &Folder) {
    for d in f.tree.dirs.iter().rev() {
        let _ = fs::remove_dir(f.path.join(d));
    }
    let _ = fs::remove_dir(&f.path);
}

/// Windows Installer takes its own back. What the person added or changed waits aside meanwhile.
fn undo_msi(sysroot: &WinSysroot, r: &Record, p: &Plan) -> io::Result<()> {
    let code = r.uninstall.as_deref().filter(|c| c.starts_with('{') && c.ends_with('}')).ok_or(io::ErrorKind::InvalidData)?;
    let runtime = crate::planner::find_runtime_binary(sysroot).ok_or(io::ErrorKind::NotFound)?;
    let mut aside: Vec<(PathBuf, PathBuf, Vec<PathBuf>)> = Vec::new();
    let mut moved = Ok(());
    for f in &r.folders {
        let mine: Vec<PathBuf> = p.stays.iter().filter_map(|s| s.strip_prefix(&f.path).ok().map(Path::to_path_buf)).collect();
        if !mine.is_empty() && moved.is_ok() {
            let to = beside(&f.path, "kept");
            moved = move_files(&f.path, &to, mine.iter());
            aside.push((f.path.clone(), to, mine));
        }
    }
    let s = moved.and_then(|()| crate::serial_bridge::wine(&runtime, &sysroot.wine_prefix()).args(["msiexec", "/x", code, "/qn"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status());
    for (home, at, files) in aside {
        for f in files.iter().filter(|f| fs::symlink_metadata(at.join(f)).is_ok()) {
            if fs::symlink_metadata(home.join(f)).is_err() {
                move_files(&at, &home, std::iter::once(f))?;
            }
        }
        let mut dirs: Vec<PathBuf> = tree(&at).map(|t| t.dirs.into_iter().collect()).unwrap_or_default();
        dirs.reverse();
        for d in dirs {
            let _ = fs::remove_dir(at.join(d));
        }
        let _ = fs::remove_dir(&at);
    }
    if s?.success() {
        Ok(())
    } else {
        Err(io::Error::other("msiexec"))
    }
}

/// Takes the installation back as `plan` sees it at this moment.
pub fn undo(sysroot: &WinSysroot, store: &Store, r: &Record) -> io::Result<Plan> {
    undo_with(sysroot, store, r, &|| Hives::now(sysroot))
}

fn undo_with(sysroot: &WinSysroot, store: &Store, r: &Record, now: &dyn Fn() -> Option<Hives>) -> io::Result<Plan> {
    let blocked = |h: Hindrance| io::Error::other(format!("{h:?}"));
    let unknown = || io::Error::other("registry");
    let mut hives = now().ok_or_else(unknown)?;
    let mut p = plan(sysroot, store, &hives, r).map_err(blocked)?;
    if r.msi && still_listed(&hives, r) {
        undo_msi(sysroot, r, &p)?;
        hives = now().ok_or_else(unknown)?;
        if still_listed(&hives, r) {
            return Err(io::Error::other("msiexec"));
        }
        let was = p;
        p = match plan(sysroot, store, &hives, r) {
            Ok(p) => p,
            Err(Hindrance::Nothing) => Plan::default(),
            Err(h) => return Err(blocked(h)),
        };
        (p.size, p.files) = (was.size, was.files);
    }
    remove_registry(sysroot, &hives, r, &p)?;
    for l in &p.links {
        fsops::to_trash(sysroot, l)?;
        // Its folder in the Start menu, when nothing else is there.
        if let Some(d) = l.parent().filter(|d| !d.ends_with("Programs") && !d.ends_with("Start Menu") && !d.ends_with("Desktop")) {
            let _ = fs::remove_dir(d);
        }
    }
    for f in &r.folders {
        if p.whole.contains(&f.path) {
            // Once more: the registry took a moment.
            let same = tree(&f.path).is_some_and(|now| now.dirs.is_subset(&f.tree.dirs) && now.files.iter().all(|(n, m)| f.tree.files.get(n) == Some(m)));
            if !same {
                return Err(io::Error::other("changed"));
            }
            fsops::to_trash(sysroot, &f.path)?;
        } else if let Some((_, files)) = p.parts.iter().find(|(d, _)| *d == f.path) {
            let still: Vec<&PathBuf> = files.iter().filter(|n| fs::symlink_metadata(f.path.join(n)).is_ok_and(|m| f.tree.files.get(*n) == Some(&mark(&m)))).collect();
            if !still.is_empty() {
                let to = beside(&f.path, "removed");
                let moved = move_files(&f.path, &to, still.into_iter());
                fsops::to_trash(sysroot, &to)?;
                moved?;
            }
            drop_empty(f);
        }
    }
    forget(store, r);
    Ok(p)
}

fn still_listed(hives: &Hives, r: &Record) -> bool {
    let Some(u) = r.uninstall.as_deref() else { return false };
    let end = format!("{UNINSTALL}{}", u.to_lowercase());
    Hive::ALL.iter().any(|h| !winreg::parse(hives.text(*h), &|n| n.ends_with(&end)).is_empty())
}

/// After the program's own uninstaller: takes what it left. Nothing happens while the program is
/// still in the list, since the person may have changed their mind.
pub fn clean_up(sysroot: &WinSysroot, store: &Store, key: &str) {
    let Some(r) = records(store).into_iter().find(|r| r.uninstall.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(key))) else { return };
    // Many uninstallers go on in a process of their own.
    for _ in 0..15 {
        // A registry that cannot be read is no proof.
        if Hives::now(sysroot).is_some_and(|h| !still_listed(&h, &r)) {
            match undo(sysroot, store, &r) {
                Err(e) => eprintln!("favor-win: {e}"),
                Ok(p) if p.is_empty() => {}
                Ok(p) => println!("{}: {} + {}", r.title, p.files, p.registry()),
            }
            // The program is gone: a later one of this name has a record of its own.
            forget(store, &r);
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// The record a key of the list of programs or a file of the program belongs to.
pub fn find(store: &Store, key: &str, target: Option<&Path>) -> Option<Record> {
    let by_key = |r: &Record| !key.is_empty() && (r.id == key || r.uninstall.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(key)));
    let by_file = |r: &Record| target.is_some_and(|t| r.folders.iter().any(|f| t.starts_with(&f.path)) || r.links.iter().any(|(l, _)| l == t));
    let all = records(store);
    all.iter().find(|r| by_key(r)).or_else(|| all.iter().find(|r| by_file(r))).cloned()
}

/// `favor-win undo-install`: shows what goes and what stays, and asks. 0: done, 2: no record.
pub fn undo_with_question(sysroot: &WinSysroot, key: &str, target: &str) -> i32 {
    use crate::notice::{ask, Choice};
    let store = Store::system();
    let file = PathBuf::from(target);
    let file = if target.is_empty() || file.exists() { file } else { sysroot.win_to_linux(target).unwrap_or(file) };
    let file = if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) { link_target(sysroot, &file).unwrap_or(file) } else { file };
    let Some(r) = find(&store, key, Some(file.as_path()).filter(|_| !target.is_empty())) else { return 2 };
    let Some(hives) = Hives::now(sysroot) else { return 1 };
    let p = match plan(sysroot, &store, &hives, &r) {
        Ok(p) => p,
        Err(h) => {
            let n = crate::notice::about_no_undo(&r.title, &h);
            eprintln!("{}\n{}", n.heading, n.note);
            ask(&n);
            return 1;
        }
    };
    let names = |v: &mut dyn Iterator<Item = &PathBuf>| v.map(|f| sysroot.linux_to_win(f).unwrap_or_else(|| f.display().to_string())).collect::<Vec<_>>();
    let folders = names(&mut p.whole.iter().chain(p.parts.iter().map(|(f, _)| f)));
    let n = crate::notice::about_undo(&r.title, &folders, &p, r.msi, &names(&mut p.stays.iter()));
    if ask(&n) != Choice::Primary {
        return 1;
    }
    let done = undo(sysroot, &store, &r);
    if let Err(e) = &done {
        eprintln!("favor-win: {e}");
    }
    let saved = backup(sysroot, &r);
    ask(&crate::notice::about_undone(&r.title, done.is_ok(), saved.exists().then(|| sysroot.linux_to_win(&saved)).flatten()));
    i32::from(done.is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Place {
        _d: tempfile::TempDir,
        s: WinSysroot,
        store: Store,
        c: PathBuf,
    }

    const OLD: &str = "WINE REGISTRY Version 2\n\n[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Run] 1\n#time=1\n\"Old\"=\"C:\\\\Old\\\\old.exe\"\n\n[Software\\\\Classes\\\\*\\\\shell] 1\n#time=1\n@=\"\"\n";

    impl Place {
        fn new() -> Self {
            let d = tempfile::tempdir().unwrap();
            let home = fs::canonicalize(d.path()).unwrap();
            let s = WinSysroot::new(home.join("favoros"), "User");
            s.initialize().unwrap();
            s.ensure_wine_prefix().unwrap();
            let store = Store { own: home.join("own"), admin: home.join("trust.json") };
            fs::create_dir_all(dir_of(&store)).unwrap();
            let p = Self { c: s.drive_c(), s, store, _d: d };
            p.hives(OLD, "");
            p
        }

        fn hives(&self, machine: &str, user: &str) {
            fs::write(self.s.wine_prefix().join("system.reg"), machine).unwrap();
            fs::write(self.s.wine_prefix().join("user.reg"), user).unwrap();
        }

        fn now(&self) -> Hives {
            Hives::on_disk(&self.s).unwrap()
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let p = self.c.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            p
        }

        /// A stand-in for an installer.
        fn install(&self, id: &str) -> Record {
            let b = Before::take(&self.s, &self.now());
            for f in ["App/app.exe", "App/lib/a.dll", "App/lib/b.dll", "App/settings.ini"] {
                self.put(&format!("Program Files/{f}"), f);
            }
            // Made at the same time by something else.
            self.put("Program Files/Stranger/x.txt", "x");
            self.hives(&machine(b.time), "");
            compare(&self.s, &b, &self.now(), id, "setup").unwrap()
        }

        fn plan(&self, r: &Record) -> Result<Plan, Hindrance> {
            plan(&self.s, &self.store, &self.now(), r)
        }
    }

    const APP: &str = "C:\\\\Program Files\\\\App";
    const ID: &str = "{11111111-2222-3333-4444-555555555555}";

    fn key(name: &str, time: u64, values: &str) -> String {
        format!("\n[{}] 1\n#time={time:x}\n{values}\n", name.replace('\\', "\\\\"))
    }

    fn machine(t: u64) -> String {
        OLD.replace("\"Old\"", &format!("\"App\"=\"{APP}\\\\app.exe\"\n\"Old\"")).replacen("#time=1", &format!("#time={t:x}"), 1)
            + &key(&format!("Software\\Classes\\CLSID\\{ID}\\InprocServer32"), t, &format!("@=\"{APP}\\\\lib\\\\a.dll\""))
            + &key("Software\\Classes\\*\\shellex\\ContextMenuHandlers\\App", t, &format!("@=\"{ID}\""))
            + &key("Software\\Vendor\\App", t, &format!("\"Path\"=\"{APP}\""))
            + &key("Software\\Vendor\\App\\Options", t, "\"n\"=dword:00000001")
            + &key("Software\\Other", t, "\"x\"=\"C:\\\\Program Files\\\\App Two\\\\y\"")
            + &key("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\App", t, &format!("\"DisplayName\"=\"App 1.0\"\n\"UninstallString\"=\"{APP}\\\\unins.exe\""))
    }

    #[test]
    fn records_and_plans() {
        let p = Place::new();
        let r = p.install("1");
        assert_eq!((r.title.as_str(), r.uninstall.as_deref(), r.msi), ("App 1.0", Some("App"), false));
        assert_eq!(r.folders.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [p.c.join("Program Files/App")]);
        let plan = p.plan(&r).unwrap();
        assert_eq!((plan.whole.len(), plan.files, plan.parts.len(), plan.stays.len()), (1, 4, 0, 0));
        let mut keys: Vec<String> = plan.keys.iter().map(|k| k.1.clone()).collect();
        keys.sort();
        // Keys without data are not in the file; the highest ones with data stand for all.
        assert_eq!(
            keys,
            [
                "Software\\Classes\\*\\shellex\\ContextMenuHandlers\\App",
                &format!("Software\\Classes\\CLSID\\{ID}\\InprocServer32"),
                "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\App",
                "Software\\Vendor\\App",
            ]
        );
        assert_eq!(plan.values.iter().map(|v| v.2.as_str()).collect::<Vec<_>>(), ["App"]);
        let (back, away) = registry_files(&p.now(), &plan).unwrap();
        assert!(back.contains("\"n\"=dword:00000001") && !back.contains("App Two"));
        assert!(away.contains("\"App\"=-") && away.contains("[-HKEY_LOCAL_MACHINE\\Software\\Vendor\\App]") && !away.contains("Old"));
    }

    #[test]
    fn what_changed_later_stays() {
        let p = Place::new();
        let r = p.install("1");
        std::thread::sleep(Duration::from_millis(20));
        let own = p.put("Program Files/App/lib/my notes.txt", "mine");
        let changed = p.put("Program Files/App/settings.ini", "other text");
        let text = fs::read_to_string(p.s.wine_prefix().join("system.reg")).unwrap();
        // One setting was changed, a key was added, the entry for the start was changed.
        let text = text.replace("\"n\"=dword:00000001", "\"n\"=dword:00000002").replace("App\\\\app.exe\"", "App\\\\app.exe -quiet\"") + &key("Software\\Classes\\CLSID\\{X}", 9, "@=\"y\"");
        p.hives(&text, "");
        let plan = p.plan(&r).unwrap();
        assert!(plan.whole.is_empty());
        assert_eq!(plan.stays, [own.clone(), changed.clone()]);
        assert_eq!(plan.files, 3);
        assert!(plan.values.iter().all(|v| v.2 == "Path") && plan.values.len() == 1, "{:?}", plan.values);
        assert!(!plan.keys.iter().any(|k| k.1.contains("Vendor") || k.1.ends_with("{X}")));
        // Without the registry, which needs the Windows layer.
        p.hives(OLD, "");
        undo_with(&p.s, &p.store, &r, &|| Hives::on_disk(&p.s)).unwrap();
        assert_eq!(fs::read_to_string(&own).unwrap(), "mine");
        assert_eq!(fs::read_to_string(&changed).unwrap(), "other text");
        assert!(!p.c.join("Program Files/App/app.exe").exists());
        assert!(p.c.join("Program Files/Stranger/x.txt").exists());
        let bin = p.c.join("$Recycle.Bin");
        let kept = subfolders(&bin);
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read_to_string(kept[0].join("lib/a.dll")).unwrap(), "App/lib/a.dll");
    }

    #[test]
    fn refuses_what_is_not_certain() {
        let p = Place::new();
        let mut r = p.install("1");
        // A program that was put into the same folder later.
        let text = fs::read_to_string(p.s.wine_prefix().join("system.reg")).unwrap();
        p.hives(&(text.clone() + &key("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Plug", 9, &format!("\"DisplayName\"=\"Plug\"\n\"UninstallString\"=\"{APP}\\\\plug.exe\""))), "");
        assert_eq!(p.plan(&r), Err(Hindrance::Shared("Plug".into())));
        p.hives(&text, "");
        let other = Record { id: "2".into(), title: "Two".into(), ..r.clone() };
        save(&p.store, &other).unwrap();
        assert_eq!(p.plan(&r), Err(Hindrance::Shared("Two".into())));
        forget(&p.store, &other);
        assert!(p.plan(&r).is_ok());
        r.mixed = true;
        assert_eq!(p.plan(&r), Err(Hindrance::Mixed));
        assert!(undo_with(&p.s, &p.store, &r, &|| Hives::on_disk(&p.s)).is_err() && p.c.join("Program Files/App/app.exe").exists());
        // The folder is a link to another place now.
        r.mixed = false;
        let (app, moved) = (p.c.join("Program Files/App"), p.c.join("Moved"));
        fs::rename(&app, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &app).unwrap();
        p.hives(OLD, "");
        assert_eq!(p.plan(&r), Err(Hindrance::Nothing));
    }

    #[test]
    fn leftovers_only_after_the_program_is_gone() {
        let p = Place::new();
        let r = p.install("1");
        save(&p.store, &r).unwrap();
        assert!(still_listed(&p.now(), &r));
        p.hives(OLD, "");
        assert!(!still_listed(&p.now(), &r));
        assert_eq!(find(&p.store, "app", None).map(|r| r.id), Some("1".into()));
        assert_eq!(find(&p.store, "", Some(&p.c.join("Program Files/App/app.exe"))).map(|r| r.id), Some("1".into()));
        assert_eq!(find(&p.store, "", Some(&p.c.join("Program Files/Application/app.exe"))), None);
        fs::remove_file(p.s.wine_prefix().join("system.reg")).unwrap();
        assert!(Hives::on_disk(&p.s).is_none());
    }

    #[test]
    fn nothing_without_a_folder_of_its_own() {
        let p = Place::new();
        p.put("Program Files/App/app.exe", "before");
        let b = Before::take(&p.s, &p.now());
        p.put("Program Files/App/new.dll", "update");
        p.hives(&machine(b.time), "");
        assert_eq!(compare(&p.s, &b, &p.now(), "1", "setup"), None);
    }

    #[test]
    fn names_a_folder() {
        let r = "c:\\program files\\app";
        for t in ["c:\\program files\\app", "\"c:\\program files\\app\\a.exe\" %1", "x;c:\\program files\\app;y"] {
            assert!(names(t, r), "{t}");
        }
        for t in ["c:\\program files\\app two\\a", "c:\\program files\\application", "abc:\\program files\\app"] {
            assert!(!names(t, r), "{t}");
        }
    }
}
