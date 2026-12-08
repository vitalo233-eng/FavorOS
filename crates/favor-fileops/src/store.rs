//! Persistent user state in `~/.config/favor-files/` (pure-Rust TOML):
//! - `bookmarks.toml`: user sidebar bookmarks (name + path)
//! - `tags.toml`: Finder-style 7 colored tags assigned to file paths
//! - `views.toml`: per-folder remembered view mode, icon size, sort, grouping, and UI prefs.

use crate::fsops::{GroupBy, Sort};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The 7 Finder-style tag definitions: (id, hex color).
pub const FINDER_TAGS: [(&str, u32); 7] = [
    ("red", 0xEF4444),
    ("orange", 0xF97316),
    ("yellow", 0xEAB308),
    ("green", 0x22C55E),
    ("blue", 0x3B82F6),
    ("purple", 0xA855F7),
    ("gray", 0x94A3B8),
];

pub fn tag_color_rgb(id: &str) -> u32 {
    FINDER_TAGS
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, c)| *c)
        .unwrap_or(0x94A3B8)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Icons,
    List,
    Columns,
    Gallery,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Icons => "icons",
            ViewMode::List => "list",
            ViewMode::Columns => "columns",
            ViewMode::Gallery => "gallery",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "list" => ViewMode::List,
            "columns" => ViewMode::Columns,
            "gallery" => ViewMode::Gallery,
            _ => ViewMode::Icons,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            ViewMode::Icons => 0,
            ViewMode::List => 1,
            ViewMode::Columns => 2,
            ViewMode::Gallery => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => ViewMode::List,
            2 => ViewMode::Columns,
            3 => ViewMode::Gallery,
            _ => ViewMode::Icons,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderView {
    pub mode: ViewMode,
    pub icon_size: u32,
    pub sort: Sort,
    pub descending: bool,
    pub folders_first: bool,
    pub group_by: GroupBy,
}

impl Default for FolderView {
    fn default() -> Self {
        Self {
            mode: ViewMode::Icons,
            icon_size: 80,
            sort: Sort::Name,
            descending: false,
            folders_first: true,
            group_by: GroupBy::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPrefs {
    pub sidebar_width: u32,
    pub sidebar_collapsed: bool,
    pub show_created: bool,
    pub show_perms: bool,
    pub show_owner: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sidebar_width: 224,
            sidebar_collapsed: false,
            show_created: false,
            show_perms: false,
            show_owner: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    pub bookmarks: Vec<Bookmark>,
    pub tags: BTreeMap<PathBuf, Vec<String>>,
    pub folder_views: HashMap<PathBuf, FolderView>,
    pub prefs: UiPrefs,
}

impl Store {
    pub fn default_config_dir() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("favor-files");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config/favor-files");
        }
        PathBuf::from("/tmp/favor-files-config")
    }

    pub fn load(dir: PathBuf) -> Self {
        let bookmarks = fs::read_to_string(dir.join("bookmarks.toml"))
            .map(|s| parse_bookmarks_toml(&s))
            .unwrap_or_default();
        let tags = fs::read_to_string(dir.join("tags.toml"))
            .map(|s| parse_tags_toml(&s))
            .unwrap_or_default();
        let (prefs, folder_views) = fs::read_to_string(dir.join("views.toml"))
            .map(|s| parse_views_toml(&s))
            .unwrap_or_else(|_| (UiPrefs::default(), HashMap::new()));
        Self {
            dir,
            bookmarks,
            tags,
            folder_views,
            prefs,
        }
    }

    pub fn tags_mtime(&self) -> Option<SystemTime> {
        fs::metadata(self.dir.join("tags.toml"))
            .and_then(|m| m.modified())
            .ok()
    }

    pub fn reload_tags(&mut self) {
        self.tags = fs::read_to_string(self.dir.join("tags.toml"))
            .map(|s| parse_tags_toml(&s))
            .unwrap_or_default();
    }

    pub fn save_bookmarks(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(
            self.dir.join("bookmarks.toml"),
            write_bookmarks_toml(&self.bookmarks),
        )
    }

    pub fn save_tags(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(self.dir.join("tags.toml"), write_tags_toml(&self.tags))
    }

    pub fn save_views(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(
            self.dir.join("views.toml"),
            write_views_toml(&self.prefs, &self.folder_views),
        )
    }

    pub fn add_bookmark(&mut self, name: String, path: PathBuf) -> bool {
        if self.bookmarks.iter().any(|b| b.path == path) {
            return false;
        }
        self.bookmarks.push(Bookmark { name, path });
        let _ = self.save_bookmarks();
        true
    }

    pub fn remove_bookmark(&mut self, path: &Path) -> bool {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|b| b.path != path);
        if self.bookmarks.len() != before {
            let _ = self.save_bookmarks();
            true
        } else {
            false
        }
    }

    pub fn rename_bookmark(&mut self, path: &Path, new_name: String) -> bool {
        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.path == path) {
            b.name = new_name;
            let _ = self.save_bookmarks();
            true
        } else {
            false
        }
    }

    pub fn tags_for(&self, path: &Path) -> Vec<String> {
        self.tags.get(path).cloned().unwrap_or_default()
    }

    pub fn toggle_tag(&mut self, path: &Path, tag_id: &str) {
        if !FINDER_TAGS.iter().any(|(id, _)| *id == tag_id) {
            return;
        }
        let list = self.tags.entry(path.to_path_buf()).or_default();
        if let Some(pos) = list.iter().position(|t| t == tag_id) {
            list.remove(pos);
        } else {
            list.push(tag_id.to_string());
        }
        if list.is_empty() {
            self.tags.remove(path);
        }
        let _ = self.save_tags();
    }

    pub fn set_tag(&mut self, path: &Path, tag_id: &str, enabled: bool) {
        if !FINDER_TAGS.iter().any(|(id, _)| *id == tag_id) {
            return;
        }
        if enabled {
            let list = self.tags.entry(path.to_path_buf()).or_default();
            if !list.iter().any(|t| t == tag_id) {
                list.push(tag_id.to_string());
            }
        } else if let Some(list) = self.tags.get_mut(path) {
            list.retain(|t| t != tag_id);
            if list.is_empty() {
                self.tags.remove(path);
            }
        }
        let _ = self.save_tags();
    }

    /// Renames any stored tag entry when a file moves from `old_path` to `new_path`.
    pub fn rename_path_tags(&mut self, old_path: &Path, new_path: &Path) {
        if let Some(list) = self.tags.remove(old_path) {
            if !list.is_empty() {
                self.tags.insert(new_path.to_path_buf(), list);
            }
            let _ = self.save_tags();
        }
    }

    pub fn paths_with_tag(&self, tag_id: &str) -> Vec<PathBuf> {
        self.tags
            .iter()
            .filter(|(_, ts)| ts.iter().any(|t| t == tag_id))
            .map(|(p, _)| p.clone())
            .collect()
    }

    pub fn tag_count(&self, tag_id: &str) -> usize {
        self.tags
            .values()
            .filter(|ts| ts.iter().any(|t| t == tag_id))
            .count()
    }

    pub fn view_for(&self, dir: &Path) -> FolderView {
        self.folder_views.get(dir).cloned().unwrap_or_default()
    }

    pub fn set_view_for(&mut self, dir: &Path, view: FolderView) {
        self.folder_views.insert(dir.to_path_buf(), view);
        let _ = self.save_views();
    }
}

// ---------- Minimal pure-Rust TOML codec ----------

fn toml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_unescape(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !(s.starts_with('"') && s.ends_with('"') && s.len() >= 2) {
        return None;
    }
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn toml_parse_string_array(raw: &str) -> Vec<String> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut esc = false;
    for ch in inner.chars() {
        if in_str {
            if esc {
                match ch {
                    '\\' => cur.push('\\'),
                    '"' => cur.push('"'),
                    'n' => cur.push('\n'),
                    't' => cur.push('\t'),
                    other => cur.push(other),
                }
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                out.push(std::mem::take(&mut cur));
                in_str = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_str = true;
        }
    }
    out
}

fn write_bookmarks_toml(bookmarks: &[Bookmark]) -> String {
    let mut out = String::from("# FavorOS Files user bookmarks\n");
    for b in bookmarks {
        out.push_str("\n[[bookmark]]\n");
        out.push_str(&format!("name = {}\n", toml_escape(&b.name)));
        out.push_str(&format!(
            "path = {}\n",
            toml_escape(&b.path.to_string_lossy())
        ));
    }
    out
}

fn parse_bookmarks_toml(src: &str) -> Vec<Bookmark> {
    let mut out = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_path: Option<PathBuf> = None;
    let flush = |out: &mut Vec<Bookmark>, name: &mut Option<String>, path: &mut Option<PathBuf>| {
        if let (Some(n), Some(p)) = (name.take(), path.take()) {
            out.push(Bookmark { name: n, path: p });
        }
    };
    for line in src.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l == "[[bookmark]]" {
            flush(&mut out, &mut cur_name, &mut cur_path);
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            let k = k.trim();
            if let Some(val) = toml_unescape(v) {
                match k {
                    "name" => cur_name = Some(val),
                    "path" => cur_path = Some(PathBuf::from(val)),
                    _ => {}
                }
            }
        }
    }
    flush(&mut out, &mut cur_name, &mut cur_path);
    out
}

fn write_tags_toml(tags: &BTreeMap<PathBuf, Vec<String>>) -> String {
    let mut out = String::from("# FavorOS Files tags\n");
    for (path, list) in tags {
        if list.is_empty() {
            continue;
        }
        out.push_str("\n[[entry]]\n");
        out.push_str(&format!("path = {}\n", toml_escape(&path.to_string_lossy())));
        let arr: Vec<String> = list.iter().map(|t| toml_escape(t)).collect();
        out.push_str(&format!("tags = [{}]\n", arr.join(", ")));
    }
    out
}

fn parse_tags_toml(src: &str) -> BTreeMap<PathBuf, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_tags: Vec<String> = Vec::new();
    let flush = |out: &mut BTreeMap<PathBuf, Vec<String>>,
                 path: &mut Option<PathBuf>,
                 tags: &mut Vec<String>| {
        if let Some(p) = path.take() {
            let t = std::mem::take(tags);
            if !t.is_empty() {
                out.insert(p, t);
            }
        } else {
            tags.clear();
        }
    };
    for line in src.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l == "[[entry]]" {
            flush(&mut out, &mut cur_path, &mut cur_tags);
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            match k.trim() {
                "path" => {
                    if let Some(val) = toml_unescape(v) {
                        cur_path = Some(PathBuf::from(val));
                    }
                }
                "tags" => {
                    cur_tags = toml_parse_string_array(v);
                }
                _ => {}
            }
        }
    }
    flush(&mut out, &mut cur_path, &mut cur_tags);
    out
}

fn write_views_toml(prefs: &UiPrefs, views: &HashMap<PathBuf, FolderView>) -> String {
    let mut out = String::from("# FavorOS Files per-folder view settings\n\n[ui]\n");
    out.push_str(&format!("sidebar_width = {}\n", prefs.sidebar_width));
    out.push_str(&format!("sidebar_collapsed = {}\n", prefs.sidebar_collapsed));
    out.push_str(&format!("show_created = {}\n", prefs.show_created));
    out.push_str(&format!("show_perms = {}\n", prefs.show_perms));
    out.push_str(&format!("show_owner = {}\n", prefs.show_owner));
    let mut sorted: Vec<(&PathBuf, &FolderView)> = views.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (path, v) in sorted {
        out.push_str("\n[[folder]]\n");
        out.push_str(&format!("path = {}\n", toml_escape(&path.to_string_lossy())));
        out.push_str(&format!("mode = {}\n", toml_escape(v.mode.as_str())));
        out.push_str(&format!("icon_size = {}\n", v.icon_size));
        out.push_str(&format!("sort = {}\n", toml_escape(v.sort.as_str())));
        out.push_str(&format!("descending = {}\n", v.descending));
        out.push_str(&format!("folders_first = {}\n", v.folders_first));
        out.push_str(&format!("group_by = {}\n", toml_escape(v.group_by.as_str())));
    }
    out
}

fn parse_views_toml(src: &str) -> (UiPrefs, HashMap<PathBuf, FolderView>) {
    let mut prefs = UiPrefs::default();
    let mut views = HashMap::new();
    let mut section = "";
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_view = FolderView::default();

    let flush = |views: &mut HashMap<PathBuf, FolderView>,
                 path: &mut Option<PathBuf>,
                 view: &mut FolderView| {
        if let Some(p) = path.take() {
            views.insert(p, std::mem::take(view));
        } else {
            *view = FolderView::default();
        }
    };

    for line in src.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l == "[ui]" {
            flush(&mut views, &mut cur_path, &mut cur_view);
            section = "ui";
            continue;
        }
        if l == "[[folder]]" {
            flush(&mut views, &mut cur_path, &mut cur_view);
            section = "folder";
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match section {
            "ui" => match k {
                "sidebar_width" => {
                    if let Ok(n) = v.parse::<u32>() {
                        prefs.sidebar_width = n.clamp(160, 420);
                    }
                }
                "sidebar_collapsed" => prefs.sidebar_collapsed = v == "true",
                "show_created" => prefs.show_created = v == "true",
                "show_perms" => prefs.show_perms = v == "true",
                "show_owner" => prefs.show_owner = v == "true",
                _ => {}
            },
            "folder" => match k {
                "path" => {
                    if let Some(s) = toml_unescape(v) {
                        cur_path = Some(PathBuf::from(s));
                    }
                }
                "mode" => {
                    if let Some(s) = toml_unescape(v) {
                        cur_view.mode = ViewMode::parse(&s);
                    }
                }
                "icon_size" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cur_view.icon_size = n.clamp(48, 160);
                    }
                }
                "sort" => {
                    if let Some(s) = toml_unescape(v) {
                        cur_view.sort = Sort::parse(&s);
                    }
                }
                "descending" => cur_view.descending = v == "true",
                "folders_first" => cur_view.folders_first = v == "true",
                "group_by" => {
                    if let Some(s) = toml_unescape(v) {
                        cur_view.group_by = GroupBy::parse(&s);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    flush(&mut views, &mut cur_path, &mut cur_view);
    (prefs, views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_tags_and_views_toml_roundtrip() {
        let dir = std::env::temp_dir().join(format!("favor-fileops-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut st = Store::load(dir.clone());
        assert!(st.add_bookmark("Проекты \"2026\"".into(), PathBuf::from("/tmp/a\\b")));
        assert!(!st.add_bookmark("Dup".into(), PathBuf::from("/tmp/a\\b")));
        assert!(st.rename_bookmark(Path::new("/tmp/a\\b"), "Work".into()));

        st.toggle_tag(Path::new("/tmp/photo.png"), "red");
        st.toggle_tag(Path::new("/tmp/photo.png"), "blue");
        st.toggle_tag(Path::new("/tmp/doc.pdf"), "green");

        st.prefs.sidebar_width = 260;
        st.prefs.show_owner = true;
        st.set_view_for(
            Path::new("/tmp/docs"),
            FolderView {
                mode: ViewMode::Columns,
                icon_size: 96,
                sort: Sort::Modified,
                descending: true,
                folders_first: false,
                group_by: GroupBy::Date,
            },
        );

        let reloaded = Store::load(dir.clone());
        assert_eq!(reloaded.bookmarks.len(), 1);
        assert_eq!(reloaded.bookmarks[0].name, "Work");
        assert_eq!(reloaded.bookmarks[0].path, PathBuf::from("/tmp/a\\b"));
        assert_eq!(
            reloaded.tags_for(Path::new("/tmp/photo.png")),
            vec!["red".to_string(), "blue".to_string()]
        );
        assert_eq!(reloaded.paths_with_tag("green"), vec![PathBuf::from("/tmp/doc.pdf")]);
        assert_eq!(reloaded.prefs.sidebar_width, 260);
        assert!(reloaded.prefs.show_owner);
        let v = reloaded.view_for(Path::new("/tmp/docs"));
        assert_eq!(v.mode, ViewMode::Columns);
        assert_eq!(v.sort, Sort::Modified);
        assert_eq!(v.group_by, GroupBy::Date);
        assert!(!v.folders_first);

        let mut st2 = reloaded;
        st2.toggle_tag(Path::new("/tmp/photo.png"), "red");
        assert_eq!(st2.tags_for(Path::new("/tmp/photo.png")), vec!["blue".to_string()]);
        assert!(st2.remove_bookmark(Path::new("/tmp/a\\b")));
        assert!(st2.bookmarks.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
