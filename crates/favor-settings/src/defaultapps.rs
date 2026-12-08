//! Settings → Default apps: which installed app opens web links, mail, music, video, photos,
//! text, PDF and folders. Candidates come from `.desktop` `MimeType=` lines (system, user and
//! Flatpak exports); the choice is written to `~/.config/mimeapps.list`
//! `[Default Applications]` (freedesktop spec, read by xdg-open, GTK/Qt apps and FavorOS Files).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// A category row and the MIME types it sets (the first one decides the current choice).
pub struct Category {
    pub mimes: &'static [&'static str],
}

pub const CATEGORIES: &[Category] = &[
    Category { mimes: &["x-scheme-handler/http", "x-scheme-handler/https", "text/html", "application/xhtml+xml"] },
    Category { mimes: &["x-scheme-handler/mailto", "message/rfc822"] },
    Category { mimes: &["audio/mpeg", "audio/flac", "audio/ogg", "audio/x-wav", "audio/mp4", "audio/x-vorbis+ogg", "audio/aac"] },
    Category { mimes: &["video/mp4", "video/x-matroska", "video/webm", "video/quicktime", "video/x-msvideo"] },
    Category { mimes: &["image/jpeg", "image/png", "image/webp", "image/gif", "image/bmp", "image/tiff", "image/svg+xml"] },
    Category { mimes: &["text/plain", "text/markdown", "text/x-log", "application/x-shellscript"] },
    Category { mimes: &["application/pdf"] },
    Category { mimes: &["inode/directory"] },
];

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: String, // desktop file id, e.g. "firefox.desktop"
    pub name: String,
}

#[derive(Debug, Clone, Default)]
struct Entry {
    name: String,
    mimes: Vec<String>,
}

fn parse_desktop(text: &str, lang: &str) -> Option<Entry> {
    let mut in_entry = false;
    let mut name = None;
    let mut name_l = None;
    let mut mimes = Vec::new();
    let mut hidden = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        match k.trim() {
            "Name" => name = Some(v.trim().to_string()),
            k if k == format!("Name[{lang}]") => name_l = Some(v.trim().to_string()),
            "MimeType" => mimes = v.split(';').map(str::trim).filter(|m| !m.is_empty()).map(String::from).collect(),
            "NoDisplay" | "Hidden" => hidden |= v.trim() == "true",
            "Type" if v.trim() != "Application" => return None,
            _ => {}
        }
    }
    if hidden && mimes.is_empty() {
        return None;
    }
    Some(Entry { name: name_l.or(name)?, mimes })
}

pub fn data_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(h) = std::env::var_os("HOME") {
        v.push(PathBuf::from(h).join(".local/share"));
    }
    v.push(PathBuf::from("/var/lib/favoros/flatpak/exports/share"));
    v.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    for d in std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into()).split(':') {
        if !d.is_empty() {
            v.push(PathBuf::from(d));
        }
    }
    v
}

/// All apps by desktop id (first data dir wins).
fn scan(dirs: &[PathBuf], lang: &str) -> BTreeMap<String, Entry> {
    let mut out = BTreeMap::new();
    for d in dirs {
        for e in fs::read_dir(d.join("applications")).into_iter().flatten().flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            if !id.ends_with(".desktop") || out.contains_key(&id) {
                continue;
            }
            if let Some(entry) = fs::read_to_string(e.path()).ok().and_then(|t| parse_desktop(&t, lang)) {
                out.insert(id, entry);
            }
        }
    }
    out
}

/// `mimeapps.list` `[Default Applications]` → mime → desktop id.
pub fn parse_defaults(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut in_sec = false;
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_sec = l == "[Default Applications]";
            continue;
        }
        if in_sec {
            if let Some((k, v)) = l.split_once('=') {
                if let Some(first) = v.split(';').map(str::trim).find(|s| !s.is_empty()) {
                    out.insert(k.trim().to_string(), first.to_string());
                }
            }
        }
    }
    out
}

/// Replaces/sets `mimes` → `id` in `[Default Applications]`, keeping every other line.
pub fn set_defaults(text: &str, mimes: &[&str], id: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut in_sec = false;
    let mut found_sec = false;
    let mut pending: Vec<&str> = mimes.to_vec();
    let flush = |lines: &mut Vec<String>, pending: &mut Vec<&str>| {
        for m in pending.drain(..) {
            lines.push(format!("{m}={id};"));
        }
    };
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            if in_sec {
                flush(&mut lines, &mut pending);
            }
            in_sec = t == "[Default Applications]";
            found_sec |= in_sec;
            lines.push(l.to_string());
            continue;
        }
        if in_sec {
            if let Some((k, _)) = t.split_once('=') {
                if mimes.contains(&k.trim()) {
                    continue; // rewritten below
                }
            }
        }
        lines.push(l.to_string());
    }
    if in_sec {
        flush(&mut lines, &mut pending);
    }
    if !found_sec {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[Default Applications]".into());
        flush(&mut lines, &mut pending);
    }
    lines.join("\n") + "\n"
}

pub fn mimeapps_path() -> PathBuf {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(c) if !c.trim().is_empty() => PathBuf::from(c).join("mimeapps.list"),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".config/mimeapps.list"),
    }
}

/// Per category: candidates (apps handling its first MIME type) and the current choice index.
pub fn load(dirs: &[PathBuf], lang: &str, mimeapps: &Path) -> Vec<(Vec<Candidate>, Option<usize>)> {
    let apps = scan(dirs, lang);
    // User choice first, then system-wide defaults (what xdg-open would use).
    let mut defaults = BTreeMap::new();
    let mut system: Vec<PathBuf> = vec![PathBuf::from("/etc/xdg/mimeapps.list")];
    system.extend(dirs.iter().map(|d| d.join("applications/mimeapps.list")));
    for f in system.iter().rev().chain(std::iter::once(&mimeapps.to_path_buf())) {
        defaults.extend(parse_defaults(&fs::read_to_string(f).unwrap_or_default()));
    }
    CATEGORIES
        .iter()
        .map(|c| {
            let mut cands: Vec<Candidate> = apps
                .iter()
                .filter(|(_, e)| c.mimes.iter().any(|m| e.mimes.iter().any(|em| em == m)))
                .map(|(id, e)| Candidate { id: id.clone(), name: e.name.clone() })
                .collect();
            cands.sort_by_key(|a| a.name.to_lowercase());
            let cur = c
                .mimes
                .iter()
                .find_map(|m| defaults.get(*m))
                .and_then(|id| cands.iter().position(|a| &a.id == id))
                // Without any default the first handler wins, like xdg-open.
                .or(if cands.is_empty() { None } else { Some(0) });
            (cands, cur)
        })
        .collect()
}

pub fn choose(mimeapps: &Path, category: usize, id: &str) -> std::io::Result<()> {
    let Some(c) = CATEGORIES.get(category) else { return Ok(()) };
    let text = fs::read_to_string(mimeapps).unwrap_or_default();
    if let Some(dir) = mimeapps.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = mimeapps.with_extension("list.tmp");
    fs::write(&tmp, set_defaults(&text, c.mimes, id))?;
    fs::rename(tmp, mimeapps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_keeps_other_sections_and_entries() {
        let t = "[Added Associations]\ntext/plain=gedit.desktop;\n\n[Default Applications]\ntext/html=old.desktop;\nimage/png=viewer.desktop;\n";
        let out = set_defaults(t, &["text/html", "x-scheme-handler/http"], "firefox.desktop");
        let d = parse_defaults(&out);
        assert_eq!(d["text/html"], "firefox.desktop");
        assert_eq!(d["x-scheme-handler/http"], "firefox.desktop");
        assert_eq!(d["image/png"], "viewer.desktop");
        assert!(out.contains("[Added Associations]\ntext/plain=gedit.desktop;"));
        let fresh = set_defaults("", &["application/pdf"], "evince.desktop");
        assert_eq!(parse_defaults(&fresh)["application/pdf"], "evince.desktop");
    }

    #[test]
    fn candidates_from_desktop_files() {
        let d = tempfile::tempdir().unwrap();
        let apps = d.path().join("share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("firefox.desktop"), "[Desktop Entry]\nType=Application\nName=Firefox\nName[ru]=Файрфокс\nMimeType=text/html;x-scheme-handler/http;\n").unwrap();
        fs::write(apps.join("vlc.desktop"), "[Desktop Entry]\nType=Application\nName=VLC\nMimeType=video/mp4;audio/mpeg;\n").unwrap();
        let ml = d.path().join("mimeapps.list");
        fs::write(&ml, "[Default Applications]\nvideo/mp4=vlc.desktop;\n").unwrap();
        let cats = load(&[d.path().join("share")], "ru", &ml);
        let (web, cur) = &cats[0];
        assert_eq!(web[0].name, "Файрфокс");
        assert_eq!(*cur, Some(0), "the only handler is the effective default");
        assert_eq!(cats[3].1, Some(0), "video default = VLC");
        choose(&ml, 0, "firefox.desktop").unwrap();
        assert_eq!(load(&[d.path().join("share")], "ru", &ml)[0].1, Some(0));
    }
}
