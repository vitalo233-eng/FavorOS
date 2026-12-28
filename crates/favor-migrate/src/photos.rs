//! The library of the Photos program of a Mac. It is a folder where pictures are called
//! `originals/3/3F2A….heic`; their own names are in its database.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};

use crate::bookmarks::Private;
use crate::copy::{fitting, Found, Item};
use crate::find::Tree;

/// Seconds from 1970 to 2001, where Apple counts from.
const APPLE: i64 = 978_307_200;

struct Asset {
    name: String,
    taken: Option<SystemTime>,
    thrown_away: bool,
}

/// (folder/file in `originals`) -> what it is. The database is read from a copy, because SQLite
/// writes beside one even to read it.
fn names(library: &Path, temp: &Path) -> Result<HashMap<PathBuf, Asset>, Box<dyn std::error::Error>> {
    let dir = Private::new(temp)?;
    let copy = dir.0.join("Photos.sqlite");
    let db = library.join("database/Photos.sqlite");
    fs::copy(&db, &copy)?;
    let wal = library.join("database/Photos.sqlite-wal");
    if wal.exists() {
        fs::copy(wal, dir.0.join("Photos.sqlite-wal"))?;
    }
    let c = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let mut out = HashMap::new();
    // The table was renamed in macOS 11.
    for table in ["ZASSET", "ZGENERICASSET"] {
        let Ok(mut q) = c.prepare(&format!(
            "SELECT IFNULL(a.ZDIRECTORY, ''), a.ZFILENAME, b.ZORIGINALFILENAME, a.ZDATECREATED, a.ZTRASHEDSTATE FROM {table} a \
             LEFT JOIN ZADDITIONALASSETATTRIBUTES b ON b.ZASSET = a.Z_PK WHERE a.ZFILENAME IS NOT NULL"
        )) else {
            continue;
        };
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let file: String = r.get(1)?;
            let taken: Option<f64> = r.get(3).ok();
            let asset = Asset {
                name: r.get::<_, Option<String>>(2)?.filter(|n| !n.is_empty() && !n.contains('/')).unwrap_or_else(|| file.clone()),
                taken: taken.and_then(|t| u64::try_from(t as i64 + APPLE).ok()).map(|t| UNIX_EPOCH + Duration::from_secs(t)),
                thrown_away: r.get::<_, Option<i64>>(4)?.unwrap_or(0) != 0,
            };
            out.insert(Path::new(&r.get::<_, String>(0)?).join(file), asset);
        }
        break;
    }
    Ok(out)
}

/// "2024-08" of a moment.
fn month(t: SystemTime) -> String {
    let days = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mp = (5 * (doe - (365 * yoe + yoe / 4 - yoe / 100)) + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}", yoe + era * 400 + i64::from(m <= 2))
}

/// All pictures of the library, by month and under their own names.
pub fn look(tree: &Tree, temp: &Path, stop: &AtomicBool) -> Found {
    let mut out = Found::default();
    let known = names(&tree.from, temp).unwrap_or_default();
    // Before macOS 10.15 they were in "Masters", by day and with their own names.
    let (root, old) = match tree.from.join("originals") {
        p if p.is_dir() => (p, false),
        _ => (tree.from.join("Masters"), true),
    };
    let mut files = Vec::new();
    let mut todo = vec![root.clone()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            out.closed += 1;
            continue;
        };
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) {
                return out;
            }
            let Ok(m) = fs::symlink_metadata(e.path()) else { continue };
            if m.is_dir() {
                todo.push(e.path());
            } else if m.is_file() && !e.file_name().to_string_lossy().starts_with('.') {
                files.push((e.path(), m));
            }
        }
    }
    let by_stem: HashMap<(&Path, &OsStr), &Asset> = known.iter().filter_map(|(p, a)| Some(((p.parent()?, p.file_stem()?), a))).collect();
    // The same order every time gives the same names: a second run finds what is here already.
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut taken = HashSet::new();
    for (path, m) in files {
        let short = path.strip_prefix(&root).unwrap_or(&path);
        // The film of a live photo is "<name>_3.mov" beside "<name>.heic".
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let main = stem.split_once('_').map_or(stem.as_str(), |(s, _)| s).to_string();
        let asset = known.get(short).or_else(|| {
            by_stem.get(&(short.parent()?, OsStr::new(&main))).copied()
        });
        if asset.is_some_and(|a| a.thrown_away) {
            continue;
        }
        let ending = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let name = asset.map_or(stem, |a| Path::new(&a.name).file_stem().unwrap_or_default().to_string_lossy().into_owned());
        let when = asset.and_then(|a| a.taken).or_else(|| m.modified().ok());
        let folder = when.filter(|_| !old).map_or_else(|| short.parent().unwrap_or(Path::new("")).display().to_string(), month);
        let to = (1u32..)
            .map(|n| tree.to.join(&folder).join(fitting(OsStr::new(&if n == 1 { format!("{name}{ending}") } else { format!("{name} ({n}){ending}") }), 0)))
            .find(|p| !taken.contains(p))
            .unwrap_or_default();
        taken.insert(to.clone());
        out.bytes += m.len();
        out.items.push(Item { from: path, to, size: m.len(), modified: when.or(m.modified().ok()), hollow: tree.mac });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::tests::put;

    #[test]
    fn months() {
        for (t, m) in [(0u64, "1970-01"), (951_782_400, "2000-02"), (1_723_852_800, "2024-08"), (1_735_689_599, "2024-12"), (1_735_689_600, "2025-01")] {
            assert_eq!(month(UNIX_EPOCH + Duration::from_secs(t)), m);
        }
    }

    #[test]
    fn pictures_get_their_names_back() {
        let t = tempfile::tempdir().unwrap();
        let lib = t.path().join("Photos Library.photoslibrary");
        for f in ["originals/3/3F2A.heic", "originals/3/3F2A_3.mov", "originals/7/77AA.jpeg", "originals/9/9999.png", "originals/A/A0A0.jpeg"] {
            put(lib.join(f), f.as_bytes());
        }
        fs::create_dir_all(lib.join("database")).unwrap();
        let c = Connection::open(lib.join("database/Photos.sqlite")).unwrap();
        c.execute_batch(
            "CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY TEXT, ZFILENAME TEXT, ZDATECREATED REAL, ZTRASHEDSTATE INTEGER);
             CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZASSET INTEGER, ZORIGINALFILENAME TEXT);
             INSERT INTO ZASSET VALUES (1,'3','3F2A.heic',745545600.5,0),(2,'7','77AA.jpeg',745545700,0),(3,'A','A0A0.jpeg',745545700,1);
             INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES (1,1,'IMG_0001.HEIC'),(2,2,'IMG_0001.jpeg'),(3,3,'IMG_0002.jpeg');",
        )
        .unwrap();
        drop(c);
        let tree = Tree { from: lib, to: "/p".into(), photos: true, mac: true, ..Tree::default() };
        let run = || {
            let f = look(&tree, t.path(), &AtomicBool::new(false));
            let mut v: Vec<String> = f.items.iter().map(|i| i.to.display().to_string()).collect();
            v.sort();
            v
        };
        let first = run();
        // The one thrown away stays there; the one the database does not know keeps its name.
        assert_eq!(first.len(), 4);
        assert_eq!(&first[..3], ["/p/2024-08/IMG_0001.heic", "/p/2024-08/IMG_0001.jpeg", "/p/2024-08/IMG_0001.mov"]);
        assert!(first[3].ends_with("/9999.png"));
        assert_eq!(run(), first);
    }

    #[test]
    fn an_old_library_keeps_its_days() {
        let t = tempfile::tempdir().unwrap();
        put(t.path().join("Masters/2015/06/01/IMG_1.JPG"), b"x");
        let tree = Tree { from: t.path().into(), to: "/p".into(), photos: true, ..Tree::default() };
        let f = look(&tree, t.path(), &AtomicBool::new(false));
        assert_eq!(f.items[0].to, PathBuf::from("/p/2015/06/01/IMG_1.JPG"));
    }
}
