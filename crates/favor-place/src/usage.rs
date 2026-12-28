//! What takes the space of a disk. A walk over all files, in the background; the last result is
//! kept, so there is something to show at once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use favor_config::away::FOLDER;
use serde::{Deserialize, Serialize};

use crate::disk::{space, Disk};
use crate::person::{self, Place};
use crate::things;

pub const SYSTEM: usize = 0;
pub const PROGRAMS: usize = 1;
pub const GAMES: usize = 2;
pub const ANDROID: usize = 3;
pub const PHOTOS: usize = 4;
pub const VIDEOS: usize = 5;
pub const MUSIC: usize = 6;
pub const DOCUMENTS: usize = 7;
pub const DOWNLOADS: usize = 8;
pub const TRASH: usize = 9;
pub const CACHE: usize = 10;
pub const OTHER: usize = 11;
pub const KINDS: usize = 12;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Seconds since 1970.
    pub at: u64,
    /// How long the count took, in seconds: a slow disk is not read again for every trifle.
    #[serde(default)]
    pub took: u64,
    pub total: u64,
    pub free: u64,
    pub kinds: [u64; KINDS],
    /// Bytes of each program, game, store and folder that can move, by its id.
    pub things: BTreeMap<String, u64>,
}

/// Where files of a kind live; a file belongs to the nearest folder above it.
#[derive(Default)]
struct Map {
    kinds: HashMap<PathBuf, usize>,
    things: HashMap<PathBuf, String>,
    start: Vec<PathBuf>,
}

fn by_name(name: &str) -> usize {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" | "gif" | "avif" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "tif" | "tiff" | "bmp" | "svg" | "psd" | "kra" | "xcf" => PHOTOS,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "mpg" | "mpeg" | "wmv" | "flv" | "m2ts" | "vob" | "3gp" => VIDEOS,
        "mp3" | "flac" | "ogg" | "opus" | "m4a" | "wav" | "aac" | "wma" | "aiff" | "ape" => MUSIC,
        "pdf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "txt" | "md" | "rtf" | "epub" | "fb2" | "djvu" | "csv" => DOCUMENTS,
        _ => OTHER,
    }
}

fn map_of(place: &Place, disk: &Disk) -> Map {
    let mut m = Map::default();
    let c = place.drive_c();
    if disk.system {
        m.start.push(place.root.clone());
        m.kinds.insert(place.root.clone(), SYSTEM);
        let mut set = |p: PathBuf, k: usize| m.kinds.insert(p, k);
        set(place.root.join("boxes"), PROGRAMS);
        set(place.root.join("android/users"), ANDROID);
        set(c.clone(), PROGRAMS);
        for (d, k) in [("Windows", SYSTEM), ("windows", SYSTEM), ("FavorOS", SYSTEM), ("XboxGames", GAMES), ("Program Files/Epic Games", GAMES), ("$Recycle.Bin", TRASH), ("Users", OTHER)] {
            set(c.join(d), k);
        }
        for e in fs::read_dir(c.join("Users")).into_iter().flatten().flatten() {
            person_map(&mut m, &e.path(), place);
        }
        // The home folder when it is not in C:\Users.
        let inode = |p: &Path| fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
        let inside = c.join("Users").join(place.home.file_name().unwrap_or_default());
        if inode(&inside).is_none() || inode(&inside) != inode(&place.home) {
            m.start.push(place.home.clone());
            m.kinds.insert(place.home.clone(), OTHER);
            person_map(&mut m, &place.home, place);
        }
    } else {
        m.start.push(disk.mount.clone());
        m.kinds.insert(disk.mount.clone(), OTHER);
        m.kinds.insert(disk.mount.join("lost+found"), SYSTEM);
        m.kinds.insert(disk.mount.join("SteamLibrary"), GAMES);
        for e in fs::read_dir(&disk.mount).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".Trash-") {
                m.kinds.insert(e.path(), TRASH);
            }
        }
        for who in fs::read_dir(disk.mount.join(FOLDER)).into_iter().flatten().flatten().map(|e| e.path()) {
            m.kinds.insert(who.clone(), PROGRAMS);
            m.kinds.insert(who.join(person::GAMES), GAMES);
            for e in fs::read_dir(&who).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("android-")) {
                m.kinds.insert(e.path(), ANDROID);
            }
        }
        for (id, key, usual) in things::USER_FOLDERS {
            if let Ok(real) = fs::canonicalize(things::user_folder(&place.home, key, usual)) {
                if real.starts_with(&disk.mount) {
                    m.kinds.insert(real, kind_of_folder(id));
                }
            }
        }
    }
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let users = real(&c.join("Users"));
    let folders = things::USER_FOLDERS.iter().filter_map(|f| things::folder(place, f.0));
    for t in things::stores(place).into_iter().chain(things::programs(place)).chain(things::game_folders(place)).chain(folders) {
        let mut at = real(&t.home);
        // /home is C:\Users under another name.
        if let (true, Ok(rest)) = (disk.system, at.strip_prefix(&place.home)) {
            let same = users.join(place.home.file_name().unwrap_or_default()).join(rest);
            if same.exists() {
                at = same;
            }
        }
        m.things.entry(at).or_insert(t.id);
    }
    m
}

fn kind_of_folder(id: &str) -> usize {
    match id {
        "downloads" => DOWNLOADS,
        "documents" => DOCUMENTS,
        "pictures" => PHOTOS,
        "videos" => VIDEOS,
        _ => MUSIC,
    }
}

fn person_map(m: &mut Map, home: &Path, place: &Place) {
    // Names of the folders are the person's own; other people here have the usual ones.
    let own = home.file_name() == place.home.file_name();
    for (id, key, usual) in things::USER_FOLDERS {
        let name = if own { things::user_folder(&place.home, key, usual) } else { home.join(usual) };
        if let Some(n) = name.file_name() {
            m.kinds.insert(home.join(n), kind_of_folder(id));
        }
    }
    let hidden = [
        (".cache", CACHE), (".config", PROGRAMS), (".local", PROGRAMS), (".var", PROGRAMS), (".wine", PROGRAMS), (".local/share/Trash", TRASH), ("AppData", PROGRAMS), ("AppData/Local/Temp", CACHE),
        ("Games", GAMES), (".local/share/Steam/steamapps", GAMES), (".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps", GAMES),
    ];
    for (d, k) in hidden {
        m.kinds.insert(home.join(d), k);
    }
    for e in fs::read_dir(home.join(".var/app")).into_iter().flatten().flatten() {
        m.kinds.insert(e.path().join("cache"), CACHE);
    }
}

/// Walks the disk. `None`: stopped. `tick`: bytes seen so far.
pub fn look(place: &Place, disk: &Disk, stop: &dyn Fn() -> bool, tick: &dyn Fn(u64)) -> Option<Usage> {
    let begun = std::time::Instant::now();
    let map = map_of(place, disk);
    let mut out = Usage { at: favor_config::opened::now(), ..Default::default() };
    let mut seen: HashSet<u64> = HashSet::new();
    let mut names: Vec<&String> = Vec::new();
    let mut sizes: Vec<u64> = Vec::new();
    // A game inside the folder of games is a part of it.
    let mut inside: Vec<Option<usize>> = Vec::new();
    let mut all = 0u64;
    let mut n = 0u32;
    for start in &map.start {
        let Ok(top) = fs::metadata(start) else { continue };
        // (folder, kind, thing)
        let mut todo: Vec<(PathBuf, usize, Option<usize>)> = vec![(start.clone(), OTHER, None)];
        while let Some((dir, kind, thing)) = todo.pop() {
            let kind = map.kinds.get(&dir).copied().unwrap_or(kind);
            let thing = match map.things.get(&dir) {
                Some(id) => {
                    names.push(id);
                    sizes.push(0);
                    inside.push(thing);
                    Some(names.len() - 1)
                }
                None => thing,
            };
            if stop() {
                return None;
            }
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.dev() != top.dev() || m.nlink() > 1 && !m.is_dir() && !seen.insert(m.ino()) {
                    continue;
                }
                let bytes = m.blocks() * 512;
                all += bytes;
                let mut at = thing;
                if m.is_dir() {
                    todo.push((e.path(), kind, thing));
                } else if let Some(id) = map.things.get(&e.path()) {
                    names.push(id);
                    sizes.push(0);
                    inside.push(thing);
                    at = Some(names.len() - 1);
                }
                // The person's own folders tell nothing of their files; the names do.
                let k = if kind == OTHER && m.is_file() { by_name(&e.file_name().to_string_lossy()) } else { kind };
                out.kinds[k] += bytes;
                if let Some(i) = at {
                    sizes[i] += bytes;
                }
                n += 1;
                if n % 4096 == 0 {
                    tick(all);
                }
            }
        }
    }
    // What is inside comes after what it is in.
    for i in (0..sizes.len()).rev() {
        if let Some(outer) = inside[i] {
            sizes[outer] += sizes[i];
        }
    }
    for (name, size) in names.into_iter().zip(sizes) {
        *out.things.entry(name.clone()).or_insert(0) += size;
    }
    for g in crate::steam::games(&place.home) {
        out.things.insert(format!("steam:{}", g.id), g.size);
    }
    (out.total, out.free) = space(&disk.mount);
    out.took = begun.elapsed().as_secs();
    // What belongs to nobody here: the system itself, the journal of the file system.
    let used = out.total.saturating_sub(out.free);
    let counted: u64 = out.kinds.iter().sum();
    out.kinds[if disk.system { SYSTEM } else { OTHER }] += used.saturating_sub(counted);
    Some(out)
}

fn file(place: &Place, disk: &Disk) -> PathBuf {
    let name = if disk.system { "system".into() } else if disk.uuid.is_empty() { disk.name.clone() } else { disk.uuid.clone() };
    place.home.join(".cache/favor-place").join(format!("{name}.json"))
}

pub fn kept(place: &Place, disk: &Disk) -> Option<Usage> {
    let mut u: Usage = serde_json::from_str(&fs::read_to_string(file(place, disk)).ok()?).ok()?;
    let was = u.total.saturating_sub(u.free);
    (u.total, u.free) = space(&disk.mount);
    // Changed since: the difference is not known by kind until it is counted anew.
    let now = u.total.saturating_sub(u.free);
    let rest = if disk.system { SYSTEM } else { OTHER };
    u.kinds[rest] = (u.kinds[rest] + now).saturating_sub(was);
    Some(u)
}

pub fn keep(place: &Place, disk: &Disk, u: &Usage) -> std::io::Result<()> {
    let to = file(place, disk);
    if let Some(d) = to.parent() {
        favor_config::create_user_dir(d)?;
    }
    let new = to.with_extension("new");
    fs::write(&new, serde_json::to_string(u)?)?;
    fs::rename(new, to)
}

fn tips_file(place: &Place) -> PathBuf {
    place.home.join(".cache/favor-place/tips.json")
}

/// The advice of the last count.
pub fn kept_tips(place: &Place) -> Vec<crate::tips::Tip> {
    fs::read_to_string(tips_file(place)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn keep_tips(place: &Place, tips: &[crate::tips::Tip]) -> std::io::Result<()> {
    let to = tips_file(place);
    if let Some(d) = to.parent() {
        favor_config::create_user_dir(d)?;
    }
    fs::write(to, serde_json::to_string(tips)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_is_counted_once_in_its_place() {
        let (_t, p) = things::tests::bed();
        let put = |f: PathBuf, kb: usize| {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, vec![1u8; kb * 1024]).unwrap();
        };
        let c = p.drive_c();
        put(c.join("Program Files/App/a.exe"), 400);
        fs::write(p.home.join(".local/share/applications/a.desktop"), format!("[Desktop Entry]\nName=App\nExec=favor-win \"{}\"\n", c.join("Program Files/App/a.exe").display())).unwrap();
        put(c.join("Windows/system32/k.dll"), 200);
        put(p.root.join("boxes/ubuntu/rootfs/usr/x"), 300);
        put(p.root.join("android/users/alex/private/data/d"), 120);
        put(p.home.join("Downloads/a.mp4"), 500);
        put(p.home.join("trip/a.JPG"), 80);
        put(p.home.join("Games/Rocket/bin/data"), 640);
        put(p.home.join(".cache/x/y"), 160);
        put(p.home.join("Videos/film.mkv"), 720);
        fs::hard_link(p.home.join("Videos/film.mkv"), p.home.join("Videos/again.mkv")).unwrap();
        std::os::unix::fs::symlink(p.home.join("Videos"), p.home.join("Music")).unwrap();
        let disk = Disk { mount: p.root.clone(), system: true, ..Default::default() };
        let u = look(&p, &disk, &|| false, &|_| {}).unwrap();
        let about = |k: usize, kb: u64| {
            let got = u.kinds[k] / 1024;
            assert!(got >= kb && got <= kb + 60, "{k}: {got} for {kb}");
        };
        about(DOWNLOADS, 500);
        about(PHOTOS, 80);
        about(GAMES, 640);
        about(CACHE, 160);
        about(VIDEOS, 720);
        about(ANDROID, 120);
        about(PROGRAMS, 700);
        let id = |s: &str| u.things.iter().find(|(k, _)| k.ends_with(s)).map(|(_, v)| v / 1024).unwrap_or(0);
        assert!((400..440).contains(&id("Program Files/App")) && (640..700).contains(&id("Rocket")) && (300..340).contains(&id("box:ubuntu")));
        assert!((500..540).contains(&id("folder:downloads")));
        assert!((640..700).contains(&id("/Games")));
        assert_eq!(u.kinds.iter().sum::<u64>(), u.total - u.free);
        keep(&p, &disk, &u).unwrap();
        assert_eq!(kept(&p, &disk).unwrap().things, u.things);
        assert!(look(&p, &disk, &|| true, &|_| {}).is_none());
    }
}
