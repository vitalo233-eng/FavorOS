//! Freedesktop `~/.local/share/recently-used.xbel` reader and writer
//! (interoperable with GTK / GNOME Files / Nautilus).

use crate::fsops::{format_iso_utc, parse_iso_utc};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_RECENT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentEntry {
    pub path: PathBuf,
    pub mime: String,
    pub added: SystemTime,
    pub modified: SystemTime,
    pub visited: SystemTime,
    pub app_name: String,
    pub count: u32,
}

/// Default path for the freedesktop recent-files journal.
pub fn default_xbel_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("recently-used.xbel");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/recently-used.xbel");
    }
    PathBuf::from("/tmp/recently-used.xbel")
}

/// Encodes a local filesystem path as an RFC 3986 `file://` URI.
pub fn path_to_file_uri(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::from("file://");
    for &b in bytes {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes a `file://` URI back into a local filesystem `PathBuf`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Strip optional `localhost` authority.
    let raw_path = if let Some(after) = rest.strip_prefix("localhost/") {
        format!("/{after}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        return None;
    };
    let bytes = raw_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(xml_unescape(&rest[..end]))
}

/// Parses an XBEL XML string into `RecentEntry` items sorted newest-first.
pub fn parse_xbel(xml: &str) -> Vec<RecentEntry> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel_start) = xml[pos..].find("<bookmark ") {
        let start = pos + rel_start;
        let Some(rel_end) = xml[start..].find("</bookmark>") else {
            break;
        };
        let block = &xml[start..start + rel_end];
        pos = start + rel_end + "</bookmark>".len();

        let header = block.split('>').next().unwrap_or("");
        let Some(href) = extract_attr(header, "href") else {
            continue;
        };
        let Some(path) = file_uri_to_path(&href) else {
            continue;
        };
        let now = SystemTime::now();
        let added = extract_attr(header, "added")
            .and_then(|s| parse_iso_utc(&s))
            .unwrap_or(now);
        let modified = extract_attr(header, "modified")
            .and_then(|s| parse_iso_utc(&s))
            .unwrap_or(added);
        let visited = extract_attr(header, "visited")
            .and_then(|s| parse_iso_utc(&s))
            .unwrap_or(modified);

        let mime = block
            .find("<mime:mime-type ")
            .and_then(|i| extract_attr(&block[i..], "type"))
            .unwrap_or_else(|| "application/octet-stream".into());
        let app_name = block
            .find("<bookmark:application ")
            .and_then(|i| extract_attr(&block[i..], "name"))
            .unwrap_or_else(|| "FavorOS Files".into());
        let count = block
            .find("<bookmark:application ")
            .and_then(|i| extract_attr(&block[i..], "count"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1);

        out.push(RecentEntry {
            path,
            mime,
            added,
            modified,
            visited,
            app_name,
            count,
        });
    }
    out.sort_by(|a, b| b.visited.cmp(&a.visited).then_with(|| b.modified.cmp(&a.modified)));
    out
}

/// Serializes `RecentEntry` items to standard freedesktop XBEL XML.
pub fn write_xbel(entries: &[RecentEntry]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xbel version=\"1.0\"\n\
               xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n\
               xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\"\n\
         >\n",
    );
    for e in entries.iter().take(MAX_RECENT) {
        let href = xml_escape(&path_to_file_uri(&e.path));
        let added = format_iso_utc(e.added);
        let modified = format_iso_utc(e.modified);
        let visited = format_iso_utc(e.visited);
        let mime = xml_escape(&e.mime);
        let app = xml_escape(&e.app_name);
        out.push_str(&format!(
            "  <bookmark href=\"{href}\" added=\"{added}\" modified=\"{modified}\" visited=\"{visited}\">\n\
             \x20   <info>\n\
             \x20     <metadata owner=\"http://freedesktop.org\">\n\
             \x20       <mime:mime-type type=\"{mime}\"/>\n\
             \x20       <bookmark:applications>\n\
             \x20         <bookmark:application name=\"{app}\" exec=\"&apos;favor-files %u&apos;\" modified=\"{modified}\" count=\"{}\"/>\n\
             \x20       </bookmark:applications>\n\
             \x20     </metadata>\n\
             \x20   </info>\n\
             \x20 </bookmark>\n",
            e.count.max(1)
        ));
    }
    out.push_str("</xbel>\n");
    out
}

pub fn read_xbel_file(xbel_path: &Path) -> Vec<RecentEntry> {
    fs::read_to_string(xbel_path)
        .map(|s| parse_xbel(&s))
        .unwrap_or_default()
}

/// Records an opened/modified file into `recently-used.xbel` (updating count & timestamp if present).
pub fn record_recent(xbel_path: &Path, file_path: &Path, mime: &str) -> io::Result<()> {
    let canonical = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    let mut entries = read_xbel_file(xbel_path);
    let now = SystemTime::now();
    if let Some(existing) = entries.iter_mut().find(|e| e.path == canonical) {
        existing.visited = now;
        existing.modified = now;
        existing.mime = mime.to_string();
        existing.count = existing.count.saturating_add(1);
    } else {
        entries.push(RecentEntry {
            path: canonical,
            mime: mime.to_string(),
            added: now,
            modified: now,
            visited: now,
            app_name: "FavorOS Files".into(),
            count: 1,
        });
    }
    entries.sort_by_key(|a| std::cmp::Reverse(a.visited));
    entries.truncate(MAX_RECENT);
    if let Some(parent) = xbel_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(xbel_path, write_xbel(&entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_percent_encoding_unicode_and_spaces() {
        let p = PathBuf::from("/home/alex/Мои документы/отчёт #1 & 2.pdf");
        let uri = path_to_file_uri(&p);
        assert!(uri.starts_with("file:///home/alex/"));
        assert!(!uri.contains(' '));
        assert_eq!(file_uri_to_path(&uri), Some(p));
    }

    #[test]
    fn xbel_gtk_compat_and_record_roundtrip() {
        let gtk_sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0"
      xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks"
      xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info">
  <bookmark href="file:///home/alex/notes%20%26%20plan.txt" added="2026-10-01T10:00:00Z" modified="2026-10-02T12:30:00Z" visited="2026-10-03T15:00:00Z">
    <info>
      <metadata owner="http://freedesktop.org">
        <mime:mime-type type="text/plain"/>
        <bookmark:applications>
          <bookmark:application name="gedit" exec="&apos;gedit %u&apos;" modified="2026-10-02T12:30:00Z" count="3"/>
        </bookmark:applications>
      </metadata>
    </info>
  </bookmark>
</xbel>"#;
        let parsed = parse_xbel(gtk_sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].path, PathBuf::from("/home/alex/notes & plan.txt"));
        assert_eq!(parsed[0].mime, "text/plain");
        assert_eq!(parsed[0].app_name, "gedit");
        assert_eq!(parsed[0].count, 3);

        let dir = std::env::temp_dir().join(format!("favor-fileops-xbel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let xbel = dir.join("recently-used.xbel");
        let f1 = dir.join("План 2026.md");
        fs::write(&f1, "# plan").unwrap();

        record_recent(&xbel, &f1, "text/markdown").unwrap();
        record_recent(&xbel, &f1, "text/markdown").unwrap();
        let entries = read_xbel_file(&xbel);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].count, 2);
        assert_eq!(entries[0].mime, "text/markdown");

        let _ = fs::remove_dir_all(&dir);
    }
}
