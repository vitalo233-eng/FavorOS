//! Batch Rename engine (Finder / Nautilus style):
//! - Replace text (with case-sensitivity and include-extension toggles)
//! - Add text (before name / after name before extension)
//! - Format (Name + zero-padded number / counter / date, before or after)
//!
//! Includes live preview, duplicate/existing conflict detection, and cycle-safe execution.

use crate::fsops;
use crate::undo::rename_pairs_cycle_safe;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    Replace,
    Add,
    Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddPosition {
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatStyle {
    /// `Base 001`
    PaddedIndex,
    /// `Base 1`
    Counter,
    /// `Base 2026-12-07`
    Date,
}

#[derive(Debug, Clone)]
pub struct BatchRenameSpec {
    pub mode: BatchMode,
    // Replace mode
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub include_extension: bool,
    // Add mode
    pub add_text: String,
    pub add_pos: AddPosition,
    // Format mode
    pub base_name: String,
    pub format_style: FormatStyle,
    pub start_number: u64,
    pub place_before: bool,
    pub date_override: Option<String>,
}

impl Default for BatchRenameSpec {
    fn default() -> Self {
        Self {
            mode: BatchMode::Replace,
            find: String::new(),
            replace: String::new(),
            case_sensitive: false,
            include_extension: false,
            add_text: String::new(),
            add_pos: AddPosition::After,
            base_name: String::new(),
            format_style: FormatStyle::PaddedIndex,
            start_number: 1,
            place_before: false,
            date_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePreviewItem {
    pub src: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub dst: PathBuf,
    pub changed: bool,
    pub conflict: bool,
    pub invalid: bool,
}

#[derive(Debug, Clone)]
pub struct BatchPreview {
    pub items: Vec<RenamePreviewItem>,
    pub has_conflicts: bool,
    pub has_invalid: bool,
    pub changed_count: usize,
}

impl BatchPreview {
    pub fn can_apply(&self) -> bool {
        self.changed_count > 0 && !self.has_conflicts && !self.has_invalid
    }
}

fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    let idx = fsops::rename_stem_selection_bytes(name, is_dir);
    (&name[..idx], &name[idx..])
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let h_chars: Vec<(usize, char)> = haystack.char_indices().collect();
    let n_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    if n_lower.is_empty() {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0usize;
    while i < h_chars.len() {
        let mut ni = 0usize;
        let mut hi = i;
        let mut matched = true;
        while ni < n_lower.len() {
            if hi >= h_chars.len() {
                matched = false;
                break;
            }
            let lc: Vec<char> = h_chars[hi].1.to_lowercase().collect();
            if ni + lc.len() > n_lower.len() || n_lower[ni..ni + lc.len()] != lc[..] {
                matched = false;
                break;
            }
            ni += lc.len();
            hi += 1;
        }
        if matched {
            out.push_str(replacement);
            i = hi;
        } else {
            out.push(h_chars[i].1);
            i += 1;
        }
    }
    out
}

fn format_date_ymd(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    // SAFETY: localtime_r writes into our stack-allocated libc::tm.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

/// Computes live preview rows for `sources` under `spec`, checking collisions both within
/// the batch and against untouched siblings on disk.
pub fn preview_batch_rename(sources: &[PathBuf], spec: &BatchRenameSpec) -> BatchPreview {
    let source_set: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let pad_width = (sources.len() as u64 + spec.start_number)
        .to_string()
        .len()
        .max(3);
    let today = spec
        .date_override
        .clone()
        .unwrap_or_else(|| format_date_ymd(SystemTime::now()));

    let mut items: Vec<RenamePreviewItem> = Vec::with_capacity(sources.len());
    for (idx, src) in sources.iter().enumerate() {
        let is_dir = src.is_dir();
        let old_name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem, ext) = split_stem_ext(&old_name, is_dir);

        let new_name = match spec.mode {
            BatchMode::Replace => {
                if spec.find.is_empty() {
                    old_name.clone()
                } else if spec.include_extension {
                    if spec.case_sensitive {
                        old_name.replace(&spec.find, &spec.replace)
                    } else {
                        replace_case_insensitive(&old_name, &spec.find, &spec.replace)
                    }
                } else {
                    let new_stem = if spec.case_sensitive {
                        stem.replace(&spec.find, &spec.replace)
                    } else {
                        replace_case_insensitive(stem, &spec.find, &spec.replace)
                    };
                    format!("{new_stem}{ext}")
                }
            }
            BatchMode::Add => {
                if spec.add_text.is_empty() {
                    old_name.clone()
                } else {
                    match spec.add_pos {
                        AddPosition::Before => format!("{}{}{}", spec.add_text, stem, ext),
                        AddPosition::After => format!("{}{}{}", stem, spec.add_text, ext),
                    }
                }
            }
            BatchMode::Format => {
                let n = spec.start_number + idx as u64;
                let base = if spec.base_name.trim().is_empty() {
                    stem
                } else {
                    spec.base_name.trim()
                };
                let token = match spec.format_style {
                    FormatStyle::PaddedIndex => format!("{n:0pad_width$}"),
                    FormatStyle::Counter => format!("{n}"),
                    FormatStyle::Date => {
                        if sources.len() > 1 {
                            format!("{today} ({n})")
                        } else {
                            today.clone()
                        }
                    }
                };
                let new_stem = if spec.place_before {
                    format!("{token} {base}")
                } else {
                    format!("{base} {token}")
                };
                format!("{new_stem}{ext}")
            }
        };

        let dst = src.with_file_name(&new_name);
        let invalid = !fsops::valid_name(&new_name);
        let changed = dst != *src;
        items.push(RenamePreviewItem {
            src: src.clone(),
            old_name,
            new_name,
            dst,
            changed,
            conflict: false,
            invalid,
        });
    }

    // Count duplicate target paths within the batch.
    let mut target_counts: HashMap<PathBuf, usize> = HashMap::new();
    for it in &items {
        *target_counts.entry(it.dst.clone()).or_insert(0) += 1;
    }

    let mut has_conflicts = false;
    let mut has_invalid = false;
    let mut changed_count = 0usize;

    for it in &mut items {
        let dup_in_batch = target_counts.get(&it.dst).copied().unwrap_or(0) > 1;
        let collides_external =
            it.changed && !source_set.contains(it.dst.as_path()) && it.dst.exists();
        it.conflict = dup_in_batch || collides_external;
        if it.conflict {
            has_conflicts = true;
        }
        if it.invalid {
            has_invalid = true;
        }
        if it.changed {
            changed_count += 1;
        }
    }

    BatchPreview {
        items,
        has_conflicts,
        has_invalid,
        changed_count,
    }
}

/// Applies a validated `BatchPreview` atomically (cycle-safe) and returns `(old, new)` pairs
/// suitable for recording on the `UndoStack`.
pub fn apply_batch_rename(preview: &BatchPreview) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    if !preview.can_apply() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot apply batch rename with conflicts or invalid names",
        ));
    }
    let pairs: Vec<(PathBuf, PathBuf)> = preview
        .items
        .iter()
        .filter(|it| it.changed)
        .map(|it| (it.src.clone(), it.dst.clone()))
        .collect();
    rename_pairs_cycle_safe(&pairs)?;
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "favor-files-batch-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn replace_add_and_format_modes_with_conflict_detection() {
        let d = tmp("modes");
        let f1 = d.join("IMG_001.jpg");
        let f2 = d.join("IMG_002.jpg");
        let f3 = d.join("existing.jpg");
        fs::write(&f1, "1").unwrap();
        fs::write(&f2, "2").unwrap();
        fs::write(&f3, "3").unwrap();

        // 1. Replace mode (case-insensitive, preserving extension)
        let spec_rep = BatchRenameSpec {
            mode: BatchMode::Replace,
            find: "img_".into(),
            replace: "Photo_".into(),
            case_sensitive: false,
            include_extension: false,
            ..Default::default()
        };
        let p_rep = preview_batch_rename(&[f1.clone(), f2.clone()], &spec_rep);
        assert!(p_rep.can_apply());
        assert_eq!(p_rep.items[0].new_name, "Photo_001.jpg");
        assert_eq!(p_rep.items[1].new_name, "Photo_002.jpg");

        // 2. Add mode (before / after)
        let spec_add = BatchRenameSpec {
            mode: BatchMode::Add,
            add_text: "_final".into(),
            add_pos: AddPosition::After,
            ..Default::default()
        };
        let p_add = preview_batch_rename(&[f1.clone(), f2.clone()], &spec_add);
        assert_eq!(p_add.items[0].new_name, "IMG_001_final.jpg");
        assert_eq!(p_add.items[1].new_name, "IMG_002_final.jpg");

        // 3. Format mode (name + zero-padded number & name + date)
        let spec_fmt = BatchRenameSpec {
            mode: BatchMode::Format,
            base_name: "Отпуск".into(),
            format_style: FormatStyle::PaddedIndex,
            start_number: 1,
            ..Default::default()
        };
        let p_fmt = preview_batch_rename(&[f1.clone(), f2.clone()], &spec_fmt);
        assert_eq!(p_fmt.items[0].new_name, "Отпуск 001.jpg");
        assert_eq!(p_fmt.items[1].new_name, "Отпуск 002.jpg");

        let spec_date = BatchRenameSpec {
            mode: BatchMode::Format,
            base_name: "Отчёт".into(),
            format_style: FormatStyle::Date,
            start_number: 1,
            date_override: Some("2026-12-07".into()),
            ..Default::default()
        };
        let p_date = preview_batch_rename(&[f1.clone(), f2.clone()], &spec_date);
        assert_eq!(p_date.items[0].new_name, "Отчёт 2026-12-07 (1).jpg");
        assert_eq!(p_date.items[1].new_name, "Отчёт 2026-12-07 (2).jpg");

        // 4. Conflict detection when two items collide with each other
        let spec_dup = BatchRenameSpec {
            mode: BatchMode::Replace,
            find: "001".into(),
            replace: "002".into(),
            ..Default::default()
        };
        let p_dup = preview_batch_rename(&[f1.clone(), f2.clone()], &spec_dup);
        assert!(p_dup.has_conflicts);
        assert!(!p_dup.can_apply());

        // 5. External collision detection (`existing.jpg`)
        let spec_ext = BatchRenameSpec {
            mode: BatchMode::Replace,
            find: "IMG_001".into(),
            replace: "existing".into(),
            ..Default::default()
        };
        let p_ext = preview_batch_rename(&[f1.clone()], &spec_ext);
        assert!(p_ext.has_conflicts);

        // 6. Apply format rename and verify files on disk
        let pairs = apply_batch_rename(&p_fmt).unwrap();
        assert_eq!(pairs.len(), 2);
        assert!(d.join("Отпуск 001.jpg").exists());
        assert!(d.join("Отпуск 002.jpg").exists());

        let _ = fs::remove_dir_all(&d);
    }
}
