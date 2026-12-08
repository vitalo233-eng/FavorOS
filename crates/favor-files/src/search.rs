//! Nautilus-style recursive background search with live streaming batches,
//! immediate cancellation via generation counter, type/date filters,
//! match substring highlighting, and relative parent paths.

use crate::fsops::{self, Entry, Kind, TimeAnchors};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BATCH_SIZE: usize = 32;
const MAX_RESULTS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypeFilter {
    #[default]
    All,
    Folders,
    Documents,
    Images,
    Audio,
    Video,
    Archives,
}

impl TypeFilter {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => TypeFilter::Folders,
            2 => TypeFilter::Documents,
            3 => TypeFilter::Images,
            4 => TypeFilter::Audio,
            5 => TypeFilter::Video,
            6 => TypeFilter::Archives,
            _ => TypeFilter::All,
        }
    }

    pub fn matches(self, kind: Kind) -> bool {
        match self {
            TypeFilter::All => true,
            TypeFilter::Folders => kind.is_folder(),
            TypeFilter::Documents => kind.is_document_like(),
            TypeFilter::Images => kind == Kind::Image,
            TypeFilter::Audio => kind == Kind::Audio,
            TypeFilter::Video => kind == Kind::Video,
            TypeFilter::Archives => kind == Kind::Archive,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateFilter {
    #[default]
    Any,
    Today,
    Last7Days,
    Last30Days,
    ThisYear,
}

impl DateFilter {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => DateFilter::Today,
            2 => DateFilter::Last7Days,
            3 => DateFilter::Last30Days,
            4 => DateFilter::ThisYear,
            _ => DateFilter::Any,
        }
    }

    pub fn matches(self, modified: Option<SystemTime>, anchors: TimeAnchors) -> bool {
        if self == DateFilter::Any {
            return true;
        }
        let Some(t) = modified else { return false };
        let secs = t
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        const DAY: i64 = 86_400;
        match self {
            DateFilter::Any => true,
            DateFilter::Today => secs >= anchors.today_start,
            DateFilter::Last7Days => secs >= anchors.today_start - 7 * DAY,
            DateFilter::Last30Days => secs >= anchors.today_start - 30 * DAY,
            DateFilter::ThisYear => secs >= anchors.year_start,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub root: PathBuf,
    pub text: String,
    pub type_filter: TypeFilter,
    pub date_filter: DateFilter,
    pub show_hidden: bool,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub entry: Entry,
    pub rel_parent: String,
    pub match_prefix: String,
    pub match_part: String,
    pub match_suffix: String,
}

/// Splits `name` into `(prefix, matched, suffix)` for case-insensitive highlight rendering.
/// Returns `None` if `needle` is not contained in `name` (when `needle` is non-empty).
pub fn split_match_highlight(name: &str, needle: &str) -> Option<(String, String, String)> {
    let q = needle.trim();
    if q.is_empty() {
        return Some((name.to_string(), String::new(), String::new()));
    }
    let name_chars: Vec<(usize, char)> = name.char_indices().collect();
    let q_lower: Vec<char> = q.chars().flat_map(|c| c.to_lowercase()).collect();
    if q_lower.is_empty() {
        return Some((name.to_string(), String::new(), String::new()));
    }
    for start_i in 0..name_chars.len() {
        let mut qi = 0usize;
        let mut ni = start_i;
        let mut ok = true;
        while qi < q_lower.len() {
            if ni >= name_chars.len() {
                ok = false;
                break;
            }
            let c = name_chars[ni].1;
            let lower: Vec<char> = c.to_lowercase().collect();
            if qi + lower.len() > q_lower.len() || q_lower[qi..qi + lower.len()] != lower[..] {
                ok = false;
                break;
            }
            qi += lower.len();
            ni += 1;
        }
        if ok {
            let start_byte = name_chars[start_i].0;
            let end_byte = if ni < name_chars.len() {
                name_chars[ni].0
            } else {
                name.len()
            };
            return Some((
                name[..start_byte].to_string(),
                name[start_byte..end_byte].to_string(),
                name[end_byte..].to_string(),
            ));
        }
    }
    None
}

/// Computes a human-readable relative parent folder string under `root`.
pub fn relative_parent(root: &Path, entry_path: &Path) -> String {
    let Some(parent) = entry_path.parent() else {
        return String::new();
    };
    if parent == root {
        return String::new();
    }
    if let Ok(rel) = parent.strip_prefix(root) {
        return rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" / ");
    }
    parent.to_string_lossy().into_owned()
}

/// Runs a cancellable breadth-first recursive search, streaming batches to `on_batch`.
/// Returns `true` if completed, `false` if cancelled by a newer generation.
pub fn run_search<F>(
    query: SearchQuery,
    gen_id: u64,
    active_gen: Arc<AtomicU64>,
    mut on_batch: F,
) -> bool
where
    F: FnMut(Vec<SearchHit>, bool),
{
    let anchors = TimeAnchors::from_system_time(SystemTime::now());
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(query.root.clone());

    let mut batch: Vec<SearchHit> = Vec::with_capacity(BATCH_SIZE);
    let mut total_sent = 0usize;

    while let Some(dir) = queue.pop_front() {
        if active_gen.load(Ordering::Relaxed) != gen_id {
            return false;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let dot_hidden = fsops::read_dot_hidden(&dir);
        for e in rd.flatten() {
            if active_gen.load(Ordering::Relaxed) != gen_id {
                return false;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let hidden = fsops::is_hidden_name(&name, &dot_hidden);
            if hidden && !query.show_hidden {
                continue;
            }
            let path = e.path();
            let lmeta = match e.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_symlink = lmeta.file_type().is_symlink();
            let meta = if is_symlink {
                fs::metadata(&path).unwrap_or(lmeta)
            } else {
                lmeta
            };
            let is_dir = meta.is_dir();
            if is_dir && !is_symlink {
                queue.push_back(path.clone());
            }

            let kind = fsops::kind_of(&path, is_dir);
            if !query.type_filter.matches(kind) {
                continue;
            }
            let modified = meta.modified().ok();
            if !query.date_filter.matches(modified, anchors) {
                continue;
            }
            let Some((match_prefix, match_part, match_suffix)) =
                split_match_highlight(&name, &query.text)
            else {
                continue;
            };

            let entry = match fsops::entry_from_path(&path) {
                Some(en) => en,
                None => continue,
            };
            let rel_parent = relative_parent(&query.root, &path);
            batch.push(SearchHit {
                entry,
                rel_parent,
                match_prefix,
                match_part,
                match_suffix,
            });
            total_sent += 1;

            if batch.len() >= BATCH_SIZE {
                let to_send = std::mem::take(&mut batch);
                on_batch(to_send, false);
            }
            if total_sent >= MAX_RESULTS {
                if !batch.is_empty() {
                    on_batch(std::mem::take(&mut batch), true);
                } else {
                    on_batch(Vec::new(), true);
                }
                return true;
            }
        }
    }

    if active_gen.load(Ordering::Relaxed) != gen_id {
        return false;
    }
    on_batch(batch, true);
    true
}

/// Spawns `run_search` on a background thread.
pub fn spawn_search<F>(
    query: SearchQuery,
    gen_id: u64,
    active_gen: Arc<AtomicU64>,
    on_batch: F,
) where
    F: FnMut(Vec<SearchHit>, bool) + Send + 'static,
{
    std::thread::spawn(move || {
        // Brief yield so rapid keystrokes coalesce before walking disk.
        std::thread::sleep(Duration::from_millis(20));
        if active_gen.load(Ordering::Relaxed) != gen_id {
            return;
        }
        run_search(query, gen_id, active_gen, on_batch);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_unicode_case_insensitive() {
        let (p, m, s) = split_match_highlight("Отчёт_2026.pdf", "отчёт").unwrap();
        assert_eq!(p, "");
        assert_eq!(m, "Отчёт");
        assert_eq!(s, "_2026.pdf");

        let (p2, m2, s2) = split_match_highlight("my_Report_final.docx", "REPORT").unwrap();
        assert_eq!((p2.as_str(), m2.as_str(), s2.as_str()), ("my_", "Report", "_final.docx"));
        assert!(split_match_highlight("notes.txt", "xyz").is_none());
    }

    #[test]
    fn search_streaming_filters_and_cancellation() {
        let dir = std::env::temp_dir().join(format!("favor-files-search-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("plan.md"), "a").unwrap();
        fs::write(dir.join("sub/plan_photo.png"), "b").unwrap();
        fs::write(dir.join("sub/deep/budget.xlsx"), "c").unwrap();
        fs::write(dir.join(".secret_plan.txt"), "d").unwrap();

        let gen = Arc::new(AtomicU64::new(1));
        let mut hits = Vec::new();
        let done = run_search(
            SearchQuery {
                root: dir.clone(),
                text: "plan".into(),
                type_filter: TypeFilter::All,
                date_filter: DateFilter::Today,
                show_hidden: false,
            },
            1,
            gen.clone(),
            |batch, _finished| hits.extend(batch),
        );
        assert!(done);
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().any(|h| h.entry.name == "plan.md" && h.rel_parent.is_empty()));
        assert!(hits.iter().any(|h| h.entry.name == "plan_photo.png" && h.rel_parent == "sub"));

        // Image filter only returns plan_photo.png
        let mut img_hits = Vec::new();
        run_search(
            SearchQuery {
                root: dir.clone(),
                text: "plan".into(),
                type_filter: TypeFilter::Images,
                date_filter: DateFilter::Any,
                show_hidden: false,
            },
            1,
            gen.clone(),
            |batch, _| img_hits.extend(batch),
        );
        assert_eq!(img_hits.len(), 1);
        assert_eq!(img_hits[0].entry.name, "plan_photo.png");

        // Cancellation: active_gen != gen_id stops immediately.
        gen.store(2, Ordering::Relaxed);
        let mut cancelled_hits = Vec::new();
        let finished = run_search(
            SearchQuery {
                root: dir.clone(),
                text: "".into(),
                type_filter: TypeFilter::All,
                date_filter: DateFilter::Any,
                show_hidden: false,
            },
            1,
            gen,
            |batch, _| cancelled_hits.extend(batch),
        );
        assert!(!finished);
        assert!(cancelled_hits.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
