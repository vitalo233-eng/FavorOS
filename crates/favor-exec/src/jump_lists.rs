//! Jump lists of Windows programs: the tasks and documents a program shows in the menu of its
//! taskbar button. shell32 (`os-builder/wine`, `jumplist.c`) keeps them in the profile, here they
//! become `[Desktop Action]` groups of the program's Start menu entry, which the dock shows.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use favor_sysroot::{parse_lnk, LnkInfo, WinSysroot};

const MAX_TASKS: usize = 8;
const MAX_DESTINATIONS: usize = 8;

const CATEGORY_CUSTOM: u32 = 0;
const CATEGORY_KNOWN: u32 = 1;
const CATEGORY_TASKS: u32 = 2;
const KNOWN_FREQUENT: u32 = 1;
const FOOTER: u32 = 0xbabf_fbab;
const DOCUMENTS_MAGIC: u32 = 0x4c44_4146;
const CLSID_SHELL_LINK: [u8; 16] = [1, 0x14, 2, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];

/// Links as they stand in the file, with what was read from them.
type Links = Vec<(LnkInfo, Vec<u8>)>;

#[derive(Debug, Default, PartialEq)]
struct CustomList {
    categories: Vec<Category>,
    tasks: Links,
}

#[derive(Debug, PartialEq)]
enum Category {
    Custom(Links),
    Known(u32),
}

#[derive(Debug, PartialEq)]
struct Document {
    link: LnkInfo,
    bytes: Vec<u8>,
    is_link: bool,
    time: u64,
    uses: u32,
}

/// The lists of one application id.
#[derive(Debug, Default)]
struct AppLists {
    id: String,
    exe: Option<PathBuf>,
    changed: Option<SystemTime>,
    custom: Option<CustomList>,
    documents: Vec<Document>,
}

/// One row of the menu.
#[derive(Debug, Clone, PartialEq)]
pub struct JumpItem {
    pub title: String,
    /// Arguments of `favor-win`.
    pub args: Vec<String>,
    /// The first row of its group.
    pub starts_group: bool,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let head = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(head)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn links(&mut self) -> Option<Links> {
        let count = self.u32()?;
        let mut out = Vec::new();
        for _ in 0..count {
            // Other kinds of entries have no known length.
            if self.take(16)? != CLSID_SHELL_LINK {
                return None;
            }
            let info = parse_lnk(self.0).filter(|l| l.size > 0)?;
            let bytes = self.take(info.size)?.to_vec();
            out.push((info, bytes));
        }
        Some(out)
    }
}

/// `*.customDestinations-ms`: what the program itself put into its list.
fn parse_custom(bytes: &[u8]) -> Option<CustomList> {
    let mut r = Reader(bytes);
    if r.u32()? != 2 {
        return None;
    }
    let count = r.u32()?;
    r.u32()?;
    let mut list = CustomList::default();
    for _ in 0..count {
        match r.u32()? {
            CATEGORY_CUSTOM => {
                let len = r.u16()? as usize;
                r.take(len * 2)?;
                list.categories.push(Category::Custom(r.links()?));
            }
            CATEGORY_KNOWN => list.categories.push(Category::Known(r.u32()?)),
            CATEGORY_TASKS => list.tasks = r.links()?,
            _ => return None,
        }
        if r.u32()? != FOOTER {
            return None;
        }
    }
    Some(list)
}

/// `*.automaticDestinations-ms`: documents and links the program used, in our own format.
fn parse_documents(bytes: &[u8]) -> Option<Vec<Document>> {
    let mut r = Reader(bytes);
    if r.u32()? != DOCUMENTS_MAGIC || r.u32()? != 1 {
        return None;
    }
    let count = r.u32()?;
    let mut out = Vec::new();
    for _ in 0..count {
        let is_link = r.u32()? == 1;
        let (low, high, uses, size) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        let bytes = r.take(size as usize)?.to_vec();
        if let Some(link) = parse_lnk(&bytes) {
            out.push(Document { link, bytes, is_link, time: u64::from(high) << 32 | u64::from(low), uses });
        }
    }
    Some(out)
}

/// All lists of a profile.
pub struct JumpLists {
    lists: Vec<AppLists>,
    links_dir: PathBuf,
    kept: Vec<PathBuf>,
}

impl JumpLists {
    /// `recent`: `AppData\Roaming\Microsoft\Windows\Recent`; `links_dir`: where the links of the
    /// rows are written.
    pub fn read(sysroot: &WinSysroot, recent: &Path, links_dir: &Path) -> Self {
        let mut lists: Vec<AppLists> = Vec::new();
        for (dir, ext) in
            [("CustomDestinations", "customDestinations-ms"), ("AutomaticDestinations", "automaticDestinations-ms")]
        {
            let mut files: Vec<PathBuf> =
                fs::read_dir(recent.join(dir)).into_iter().flatten().flatten().map(|e| e.path()).collect();
            files.sort();
            for file in files.iter().filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))) {
                let Ok(owner) = fs::read_to_string(file.with_extension("owner")) else { continue };
                let field = |key: &str| owner.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("").trim();
                let id = field("id=").to_string();
                let Ok(bytes) = fs::read(file) else { continue };
                let index = lists.iter().position(|l| l.id.eq_ignore_ascii_case(&id)).unwrap_or_else(|| {
                    lists.push(AppLists { id: id.clone(), ..Default::default() });
                    lists.len() - 1
                });
                let list = &mut lists[index];
                let exe = sysroot.win_to_linux(field("exe=")).ok().and_then(|p| fs::canonicalize(p).ok());
                list.exe = exe.or(list.exe.take());
                list.changed = list.changed.max(fs::metadata(file).and_then(|m| m.modified()).ok());
                if ext.starts_with('c') {
                    list.custom = parse_custom(&bytes);
                } else {
                    list.documents = parse_documents(&bytes).unwrap_or_default();
                }
            }
        }
        Self { lists, links_dir: links_dir.to_path_buf(), kept: Vec::new() }
    }

    /// The list of a Start menu entry: by its application id, else by its program.
    fn find(&self, app_id: Option<&str>, exe: Option<&Path>) -> Option<&AppLists> {
        app_id.and_then(|id| self.lists.iter().find(|l| l.id.eq_ignore_ascii_case(id))).or_else(|| {
            let exe = fs::canonicalize(exe?).ok()?;
            self.lists.iter().filter(|l| l.exe.as_ref() == Some(&exe)).max_by_key(|l| l.changed)
        })
    }

    /// Rows for the entry `slug`; writes the links they start.
    pub fn items(&mut self, sysroot: &WinSysroot, slug: &str, app_id: Option<&str>, exe: Option<&Path>) -> Vec<JumpItem> {
        let mut groups: Vec<Vec<(String, Row)>> = Vec::new();
        let Some(list) = self.find(app_id, exe) else { return Vec::new() };
        let program = list.exe.clone().or_else(|| exe.map(Path::to_path_buf));
        let mut room = MAX_DESTINATIONS;
        let known = [Category::Known(0)];
        let categories: &[Category] = match &list.custom {
            Some(custom) => &custom.categories,
            // A program without a list of its own shows its recent documents.
            None => &known,
        };
        for category in categories {
            let mut rows: Vec<(String, Row)> = match category {
                Category::Custom(links) => {
                    links.iter().filter_map(|(link, bytes)| row(sysroot, link, bytes, program.as_deref())).collect()
                }
                Category::Known(kind) => {
                    let mut documents: Vec<&Document> = list.documents.iter().collect();
                    if *kind == KNOWN_FREQUENT {
                        documents.sort_by_key(|d| std::cmp::Reverse((d.uses, d.time)));
                    } else {
                        documents.sort_by_key(|d| std::cmp::Reverse(d.time));
                    }
                    documents
                        .into_iter()
                        .filter_map(|d| match d.is_link {
                            true => row(sysroot, &d.link, &d.bytes, program.as_deref()),
                            false => document_row(sysroot, &d.link, program.as_deref()),
                        })
                        .collect()
                }
            };
            rows.truncate(room);
            room -= rows.len();
            groups.push(rows);
        }
        if let Some(custom) = &list.custom {
            let mut rows: Vec<(String, Row)> = Vec::new();
            for (link, bytes) in &custom.tasks {
                if link.separator {
                    groups.push(std::mem::take(&mut rows));
                } else {
                    rows.extend(row(sysroot, link, bytes, program.as_deref()));
                }
            }
            groups.push(rows);
        }

        let mut out = Vec::new();
        for group in groups {
            for (i, (title, row)) in group.into_iter().enumerate() {
                if out.len() >= MAX_TASKS + MAX_DESTINATIONS {
                    break;
                }
                let args = match row {
                    Row::Open(args) => args,
                    Row::Link(bytes) => {
                        let path = self.links_dir.join(format!("{slug}-{}.lnk", out.len() + 1));
                        let _ = favor_config::create_user_dir(&self.links_dir);
                        if crate::menu_sync::write_if_changed(&path, &bytes) {
                            crate::menu_sync::chown_if_root(&path);
                        }
                        self.kept.push(path.clone());
                        vec![path.to_string_lossy().into_owned()]
                    }
                };
                out.push(JumpItem { title, args, starts_group: i == 0 });
            }
        }
        out
    }

    /// Removes the links of rows that are gone.
    pub fn finish(self) {
        for entry in fs::read_dir(&self.links_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "lnk") && !self.kept.contains(&path) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

enum Row {
    Link(Vec<u8>),
    Open(Vec<String>),
}

fn is_program(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["exe", "com", "bat", "cmd", "msi"].iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// A link: starts its program, a link to a document opens it in the program of the list.
fn row(sysroot: &WinSysroot, link: &LnkInfo, bytes: &[u8], program: Option<&Path>) -> Option<(String, Row)> {
    if link.separator {
        return None;
    }
    let target = sysroot.resolve_lnk_target(Path::new(""), link)?;
    if !is_program(&target) {
        return document_row(sysroot, link, program);
    }
    let title = link
        .title
        .clone()
        .filter(|t| !t.starts_with('@'))
        .or_else(|| link.description.clone())
        .or_else(|| target.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
    Some((title, Row::Link(bytes.to_vec())))
}

fn document_row(sysroot: &WinSysroot, link: &LnkInfo, program: Option<&Path>) -> Option<(String, Row)> {
    let target = sysroot.resolve_lnk_target(Path::new(""), link)?;
    let title = link
        .title
        .clone()
        .filter(|t| !t.starts_with('@'))
        .or_else(|| target.file_name().map(|s| s.to_string_lossy().into_owned()))?;
    let args = vec![program?.to_string_lossy().into_owned(), target.to_string_lossy().into_owned()];
    Some((title, Row::Open(args)))
}

/// Calls `changed` whenever a program of this profile changes a list, until the process ends:
/// programs make their lists at start, long before the menu is brought up to date at their exit.
pub fn watch(recent: PathBuf, changed: impl Fn() + Send + 'static) {
    let _ = std::thread::Builder::new().name("jump-lists".into()).spawn(move || {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        // One of the running programs watches; the next one takes over when it ends.
        let _ = favor_config::create_user_dir(&recent);
        let Ok(lock) = fs::File::open(&recent) else { return };
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return;
        }
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        for dir in ["CustomDestinations", "AutomaticDestinations"] {
            let dir = recent.join(dir);
            let _ = favor_config::create_user_dir(&dir);
            if let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
                let events = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE;
                unsafe { libc::inotify_add_watch(fd, path.as_ptr(), events) };
            }
        }
        let mut buf = [0u8; 4096];
        while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {
            // A list is several files; programs also change it several times in a row.
            std::thread::sleep(std::time::Duration::from_secs(2));
            let mut more = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            while unsafe { libc::poll(&mut more, 1, 0) } > 0 {
                if unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } <= 0 {
                    break;
                }
            }
            changed();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    /// A link with a target, arguments and, in its property store, a title or the separator mark.
    fn link(target: &str, args: &str, title: Option<&str>) -> Vec<u8> {
        let mut b = vec![0u8; 76];
        b[0] = 0x4C;
        b[20..24].copy_from_slice(&(1u32 << 1 | 1 << 5 | 1 << 7).to_le_bytes());
        let path = [utf16(target), vec![0, 0]].concat();
        for v in [0x24 + path.len() as u32, 0x24, 1, 0, 0, 0, 0, 0x24, 0] {
            b.extend(v.to_le_bytes());
        }
        b.extend(path);
        b.extend((args.encode_utf16().count() as u16).to_le_bytes());
        b.extend(utf16(args));
        let (format, id, value) = match title {
            Some(t) => {
                let text = [utf16(t), vec![0, 0]].concat();
                let mut v = vec![31, 0, 0, 0];
                v.extend((text.len() as u32 / 2).to_le_bytes());
                v.extend(text);
                (0xF29F_85E0_4FF9_1068_AB91_0800_2B27_B3D9u128, 2u32, v)
            }
            None => (0x9F4C_2855_9F79_4B39_A8D0_E1D4_2DE1_D5F3, 6, vec![11, 0, 0, 0, 0xff, 0xff, 0, 0]),
        };
        let g = format.to_be_bytes();
        let mut set = b"1SPS".to_vec();
        set.extend([g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6]]);
        set.extend(&g[8..]);
        set.extend((9 + value.len() as u32).to_le_bytes());
        set.extend(id.to_le_bytes());
        set.push(0);
        set.extend(value);
        set.extend([0; 4]);
        b.extend((8 + 4 + set.len() as u32 + 4).to_le_bytes());
        b.extend(0xA000_0009u32.to_le_bytes());
        b.extend((4 + set.len() as u32).to_le_bytes());
        b.extend(set);
        b.extend([0; 8]);
        b
    }

    fn custom(categories: &[(u32, &[Vec<u8>])]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [2, categories.len() as u32, 0] {
            b.extend(v.to_le_bytes());
        }
        for (kind, links) in categories {
            b.extend(kind.to_le_bytes());
            match *kind {
                CATEGORY_CUSTOM => {
                    b.extend(3u16.to_le_bytes());
                    b.extend(utf16("Cat"));
                }
                CATEGORY_KNOWN => b.extend(2u32.to_le_bytes()),
                _ => {}
            }
            if *kind != CATEGORY_KNOWN {
                b.extend((links.len() as u32).to_le_bytes());
                for l in *links {
                    b.extend(CLSID_SHELL_LINK);
                    b.extend(l);
                }
            }
            b.extend(FOOTER.to_le_bytes());
        }
        b
    }

    fn documents(list: &[(u32, u64, Vec<u8>)]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [DOCUMENTS_MAGIC, 1, list.len() as u32] {
            b.extend(v.to_le_bytes());
        }
        for (kind, time, l) in list {
            for v in [*kind, *time as u32, (*time >> 32) as u32, 1, l.len() as u32] {
                b.extend(v.to_le_bytes());
            }
            b.extend(l);
        }
        b
    }

    #[test]
    fn jump_lists_become_rows_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = WinSysroot::new(tmp.path().join("root"), "User");
        sys.initialize().unwrap();
        let app = sys.drive_c().join("Program Files/App/app.exe");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::write(&app, "x").unwrap();
        for doc in ["old.txt", "new 100%.txt"] {
            fs::write(sys.drive_c().join(doc), "x").unwrap();
        }
        let exe = r"C:\Program Files\App\app.exe";
        let recent = tmp.path().join("Recent");
        let links = tmp.path().join("links");
        fs::create_dir_all(recent.join("CustomDestinations")).unwrap();
        fs::create_dir_all(recent.join("AutomaticDestinations")).unwrap();
        fs::create_dir_all(&links).unwrap();
        fs::write(links.join("gone-1.lnk"), "x").unwrap();

        let docs = [
            (0, 5, link(r"C:\old.txt", "", Some("old.txt"))),
            (0, 1 << 33, link(r"C:\new 100%.txt", "", Some("new 100%.txt"))),
            (0, 9, link(r"C:\deleted.txt", "", Some("deleted.txt"))),
        ];
        let auto = recent.join("AutomaticDestinations/1.automaticDestinations-ms");
        fs::write(&auto, documents(&docs)).unwrap();
        fs::write(auto.with_extension("owner"), format!("id=My.App\nexe={exe}\n")).unwrap();

        let mut lists = JumpLists::read(&sys, &recent, &links);
        let rows = lists.items(&sys, "app", None, Some(&app));
        let titles = |rows: &[JumpItem]| rows.iter().map(|r| (r.title.clone(), r.starts_group)).collect::<Vec<_>>();
        assert_eq!(titles(&rows), [("new 100%.txt".into(), true), ("old.txt".into(), false)]);
        assert!(rows[0].args[0].ends_with("app.exe") && rows[0].args[1].ends_with("new 100%.txt"), "{rows:?}");
        lists.finish();
        assert!(!links.join("gone-1.lnk").exists());

        let own = custom(&[
            (CATEGORY_CUSTOM, &[link(exe, "--project a", Some("Project"))]),
            (CATEGORY_KNOWN, &[]),
            (CATEGORY_TASKS, &[link(exe, "--new", Some("Новое окно")), link(exe, "", None), link(exe, "--x", Some("X"))]),
        ]);
        let file = recent.join("CustomDestinations/1.customDestinations-ms");
        fs::write(&file, &own).unwrap();
        fs::write(file.with_extension("owner"), format!("id=My.App\nexe={exe}\n")).unwrap();
        let mut lists = JumpLists::read(&sys, &recent, &links);
        let rows = lists.items(&sys, "app", Some("my.app"), None);
        let expected = [("Project", true), ("new 100%.txt", true), ("old.txt", false), ("Новое окно", true), ("X", true)];
        assert_eq!(titles(&rows), expected.map(|(t, s)| (t.to_string(), s)));
        let saved = parse_lnk(&fs::read(&rows[3].args[0]).unwrap()).unwrap();
        assert_eq!(saved.arguments.as_deref(), Some("--new"));
        lists.finish();
        assert_eq!(fs::read_dir(&links).unwrap().count(), 3);

        let other = JumpLists::read(&sys, &recent, &links).items(&sys, "b", Some("Other"), Some(Path::new("/nothing")));
        assert!(other.is_empty());
        for cut in 0..own.len() {
            let _ = parse_custom(&own[..cut]);
        }
    }
}
