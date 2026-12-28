//! Undo / Redo stack (Ctrl+Z / Ctrl+Shift+Z) for file operations:
//! Rename, BatchRename, Move, Copy/Duplicate, Trash, Create, and GroupIntoFolder.

use crate::fsops::{self, Trashed};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use favor_sysroot::WinSysroot;

const MAX_UNDO_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub struct TrashedPair {
    pub original: PathBuf,
    pub stored: PathBuf,
}

#[derive(Debug, Clone)]
pub enum UndoAction {
    /// Single or batch rename: `(old_path, new_path)` in forward order.
    Rename { pairs: Vec<(PathBuf, PathBuf)> },
    /// Move operation: `(src_path, dst_path)` in forward order.
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    /// Copy / Duplicate operation: `(src_path, created_dst_path)`.
    Copy { pairs: Vec<(PathBuf, PathBuf)> },
    /// Items moved to Trash.
    Trash { items: Vec<TrashedPair> },
    /// Created file or folder (New Folder, New Document from template, Symlink).
    Create {
        created: PathBuf,
        is_dir: bool,
        /// Optional snapshot of file content (for small newly created files) so Redo recreates it.
        snapshot: Option<Vec<u8>>,
    },
    /// Finder "New folder with selection": created `folder` and moved `pairs` `(old, new)` into it.
    GroupIntoFolder {
        folder: PathBuf,
        moved: Vec<(PathBuf, PathBuf)>,
    },
}

impl UndoAction {
    /// Whether it has to do with a file for which `f` is true.
    pub fn touches(&self, f: impl Fn(&Path) -> bool) -> bool {
        match self {
            UndoAction::Rename { pairs } | UndoAction::Move { pairs } | UndoAction::Copy { pairs } | UndoAction::GroupIntoFolder { moved: pairs, .. } => {
                pairs.iter().any(|(a, b)| f(a) || f(b))
            }
            UndoAction::Trash { items } => items.iter().any(|t| f(&t.original) || f(&t.stored)),
            UndoAction::Create { created, .. } => f(created),
        }
    }

    pub fn kind_key(&self) -> &'static str {
        match self {
            UndoAction::Rename { .. } => "rename",
            UndoAction::Move { .. } => "move",
            UndoAction::Copy { .. } => "copy",
            UndoAction::Trash { .. } => "trash",
            UndoAction::Create { .. } => "create",
            UndoAction::GroupIntoFolder { .. } => "group_folder",
        }
    }
}

#[derive(Debug, Default)]
pub struct UndoStack {
    undo: Vec<UndoAction>,
    redo: Vec<UndoAction>,
}

impl UndoStack {
    pub fn push(&mut self, action: UndoAction) {
        self.redo.clear();
        self.undo.push(action);
        if self.undo.len() > MAX_UNDO_DEPTH {
            self.undo.remove(0);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn peek_undo_kind(&self) -> Option<&'static str> {
        self.undo.last().map(UndoAction::kind_key)
    }

    pub fn peek_redo_kind(&self) -> Option<&'static str> {
        self.redo.last().map(UndoAction::kind_key)
    }

    /// Pops the top undo action so a caller can execute it on a background thread.
    pub fn pop_for_undo(&mut self) -> Option<UndoAction> {
        self.undo.pop()
    }

    /// Pops the top redo action so a caller can execute it on a background thread.
    pub fn pop_for_redo(&mut self) -> Option<UndoAction> {
        self.redo.pop()
    }

    /// Pushes a completed undo result onto the redo stack (for background execution).
    pub fn push_redo(&mut self, action: UndoAction) {
        self.redo.push(action);
        if self.redo.len() > MAX_UNDO_DEPTH {
            self.redo.remove(0);
        }
    }

    /// Pushes a completed redo result back onto the undo stack without clearing redo.
    pub fn push_undo_keep_redo(&mut self, action: UndoAction) {
        self.undo.push(action);
        if self.undo.len() > MAX_UNDO_DEPTH {
            self.undo.remove(0);
        }
    }

    /// Undoes the most recent operation and pushes its redo counterpart onto the redo stack.
    pub fn undo(&mut self, sys: &WinSysroot) -> io::Result<Option<&'static str>> {
        let Some(action) = self.undo.pop() else {
            return Ok(None);
        };
        let key = action.kind_key();
        match execute_undo(sys, action) {
            Ok(redo_action) => {
                self.redo.push(redo_action);
                Ok(Some(key))
            }
            Err(e) => Err(e),
        }
    }

    /// Redoes the most recently undone operation and pushes it back onto the undo stack.
    pub fn redo(&mut self, sys: &WinSysroot) -> io::Result<Option<&'static str>> {
        let Some(action) = self.redo.pop() else {
            return Ok(None);
        };
        let key = action.kind_key();
        match execute_redo(sys, action) {
            Ok(undo_action) => {
                self.undo.push(undo_action);
                Ok(Some(key))
            }
            Err(e) => Err(e),
        }
    }
}

fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fsops::copy_progress(src, dst, &mut |_| true)?;
    fsops::remove_any(src)?;
    Ok(())
}

/// Safely renames a batch of `(from, to)` paths even when there are cycles (e.g. a->b, b->a)
/// by staging through temporary paths when any target collides with a source.
pub fn rename_pairs_cycle_safe(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    if pairs.len() <= 1 {
        if let Some((src, dst)) = pairs.first() {
            if src != dst {
                move_path(src, dst)?;
            }
        }
        return Ok(());
    }

    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
    let pid = std::process::id();
    for (idx, (src, dst)) in pairs.iter().enumerate() {
        if src == dst {
            continue;
        }
        let parent = src
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let tmp = fsops::unique_name(&parent, &format!(".favor-rename-tmp-{pid}-{idx}"));
        if let Err(e) = fs::rename(src, &tmp) {
            for (orig_src, staged_tmp) in staged.into_iter().rev() {
                let _ = fs::rename(&staged_tmp, &orig_src);
            }
            return Err(e);
        }
        staged.push((src.clone(), tmp));
    }

    let mut applied: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(staged.len());
    let mut non_noop_dsts: Vec<&PathBuf> = pairs
        .iter()
        .filter(|(s, d)| s != d)
        .map(|(_, d)| d)
        .collect();
    for ((orig_src, tmp), dst) in staged.iter().zip(non_noop_dsts.drain(..)) {
        if let Err(e) = move_path(tmp, dst) {
            for (applied_src, applied_dst) in applied.into_iter().rev() {
                let _ = move_path(&applied_dst, &applied_src);
            }
            let _ = fs::rename(tmp, orig_src);
            return Err(e);
        }
        applied.push((orig_src.clone(), dst.clone()));
    }
    Ok(())
}

pub fn execute_undo(_sys: &WinSysroot, action: UndoAction) -> io::Result<UndoAction> {
    match action {
        UndoAction::Rename { pairs } => {
            let reverse: Vec<(PathBuf, PathBuf)> = pairs
                .iter()
                .rev()
                .map(|(old, new)| (new.clone(), old.clone()))
                .collect();
            rename_pairs_cycle_safe(&reverse)?;
            Ok(UndoAction::Rename { pairs })
        }
        UndoAction::Move { pairs } => {
            let reverse: Vec<(PathBuf, PathBuf)> = pairs
                .iter()
                .rev()
                .map(|(src, dst)| (dst.clone(), src.clone()))
                .collect();
            rename_pairs_cycle_safe(&reverse)?;
            Ok(UndoAction::Move { pairs })
        }
        UndoAction::Copy { pairs } => {
            for (_, created) in pairs.iter().rev() {
                if fs::symlink_metadata(created).is_ok() {
                    fsops::remove_any(created)?;
                }
            }
            Ok(UndoAction::Copy { pairs })
        }
        UndoAction::Trash { items } => {
            let mut restored_pairs = Vec::with_capacity(items.len());
            for item in items.iter().rev() {
                let tr = Trashed {
                    stored: item.stored.clone(),
                    name: item
                        .original
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    original: item.original.clone(),
                    is_dir: item.stored.is_dir(),
                    size: 0,
                    deleted: None,
                };
                let restored = fsops::restore(&tr)?;
                restored_pairs.push(TrashedPair {
                    original: restored,
                    stored: item.stored.clone(),
                });
            }
            restored_pairs.reverse();
            Ok(UndoAction::Trash {
                items: restored_pairs,
            })
        }
        UndoAction::Create {
            created,
            is_dir,
            mut snapshot,
        } => {
            if !is_dir && snapshot.is_none() {
                if let Ok(meta) = fs::symlink_metadata(&created) {
                    if meta.is_file() && meta.len() <= 2 * 1024 * 1024 {
                        snapshot = fs::read(&created).ok();
                    }
                }
            }
            if fs::symlink_metadata(&created).is_ok() {
                fsops::remove_any(&created)?;
            }
            Ok(UndoAction::Create {
                created,
                is_dir,
                snapshot,
            })
        }
        UndoAction::GroupIntoFolder { folder, moved } => {
            let reverse: Vec<(PathBuf, PathBuf)> = moved
                .iter()
                .rev()
                .map(|(old, new)| (new.clone(), old.clone()))
                .collect();
            rename_pairs_cycle_safe(&reverse)?;
            if folder.is_dir() {
                let _ = fs::remove_dir(&folder);
            }
            Ok(UndoAction::GroupIntoFolder { folder, moved })
        }
    }
}

pub fn execute_redo(sys: &WinSysroot, action: UndoAction) -> io::Result<UndoAction> {
    match action {
        UndoAction::Rename { pairs } => {
            rename_pairs_cycle_safe(&pairs)?;
            Ok(UndoAction::Rename { pairs })
        }
        UndoAction::Move { pairs } => {
            rename_pairs_cycle_safe(&pairs)?;
            Ok(UndoAction::Move { pairs })
        }
        UndoAction::Copy { pairs } => {
            let mut recreated = Vec::with_capacity(pairs.len());
            for (src, dst) in &pairs {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                fsops::copy_progress(src, dst, &mut |_| true)?;
                recreated.push((src.clone(), dst.clone()));
            }
            Ok(UndoAction::Copy { pairs: recreated })
        }
        UndoAction::Trash { items } => {
            let mut re_trashed = Vec::with_capacity(items.len());
            for item in &items {
                let stored = fsops::to_trash(sys, &item.original)?;
                re_trashed.push(TrashedPair {
                    original: item.original.clone(),
                    stored,
                });
            }
            Ok(UndoAction::Trash { items: re_trashed })
        }
        UndoAction::Create {
            created,
            is_dir,
            snapshot,
        } => {
            if is_dir {
                fs::create_dir_all(&created)?;
            } else {
                if let Some(parent) = created.parent() {
                    fs::create_dir_all(parent)?;
                }
                if let Some(ref data) = snapshot {
                    fs::write(&created, data)?;
                } else {
                    fs::File::create(&created)?;
                }
            }
            Ok(UndoAction::Create {
                created,
                is_dir,
                snapshot,
            })
        }
        UndoAction::GroupIntoFolder { folder, moved } => {
            fs::create_dir_all(&folder)?;
            rename_pairs_cycle_safe(&moved)?;
            Ok(UndoAction::GroupIntoFolder { folder, moved })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "favor-fileops-undo-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn undo_and_redo_all_operations() {
        let d = tmp("all");
        let sys = WinSysroot::new(d.join("root"), "Alex");
        let work = sys.drive_c().join("Users/Alex/Documents");
        let sub = work.join("Sub");
        fs::create_dir_all(&sub).unwrap();

        let mut stack = UndoStack::default();

        // 1. Create folder + undo + redo
        let nf = work.join("NewDir");
        fs::create_dir(&nf).unwrap();
        stack.push(UndoAction::Create {
            created: nf.clone(),
            is_dir: true,
            snapshot: None,
        });
        assert!(stack.can_undo());
        assert_eq!(stack.undo(&sys).unwrap(), Some("create"));
        assert!(!nf.exists());
        assert!(stack.can_redo());
        assert_eq!(stack.redo(&sys).unwrap(), Some("create"));
        assert!(nf.is_dir());

        // 2. Rename (including cycle swap a <-> b) + undo + redo
        let fa = work.join("a.txt");
        let fb = work.join("b.txt");
        fs::write(&fa, "AAA").unwrap();
        fs::write(&fb, "BBB").unwrap();
        let swap = vec![(fa.clone(), fb.clone()), (fb.clone(), fa.clone())];
        rename_pairs_cycle_safe(&swap).unwrap();
        stack.push(UndoAction::Rename { pairs: swap });
        assert_eq!(fs::read_to_string(&fa).unwrap(), "BBB");
        assert_eq!(fs::read_to_string(&fb).unwrap(), "AAA");
        stack.undo(&sys).unwrap();
        assert_eq!(fs::read_to_string(&fa).unwrap(), "AAA");
        assert_eq!(fs::read_to_string(&fb).unwrap(), "BBB");
        stack.redo(&sys).unwrap();
        assert_eq!(fs::read_to_string(&fa).unwrap(), "BBB");

        // 3. Copy + undo + redo
        let copied = sub.join("a_copy.txt");
        fsops::copy_progress(&fa, &copied, &mut |_| true).unwrap();
        stack.push(UndoAction::Copy {
            pairs: vec![(fa.clone(), copied.clone())],
        });
        assert!(copied.exists());
        stack.undo(&sys).unwrap();
        assert!(!copied.exists());
        stack.redo(&sys).unwrap();
        assert_eq!(fs::read_to_string(&copied).unwrap(), "BBB");

        // 4. Move + undo + redo
        let moved_dst = sub.join("b.txt");
        fs::rename(&fb, &moved_dst).unwrap();
        stack.push(UndoAction::Move {
            pairs: vec![(fb.clone(), moved_dst.clone())],
        });
        assert!(moved_dst.exists() && !fb.exists());
        stack.undo(&sys).unwrap();
        assert!(fb.exists() && !moved_dst.exists());
        stack.redo(&sys).unwrap();
        assert!(moved_dst.exists() && !fb.exists());

        // 5. Trash + undo + redo
        let stored = fsops::to_trash(&sys, &moved_dst).unwrap();
        stack.push(UndoAction::Trash {
            items: vec![TrashedPair {
                original: moved_dst.clone(),
                stored,
            }],
        });
        assert!(!moved_dst.exists());
        assert_eq!(fsops::trash_count(&sys), 1);
        stack.undo(&sys).unwrap();
        assert!(moved_dst.exists());
        assert_eq!(fsops::trash_count(&sys), 0);
        stack.redo(&sys).unwrap();
        assert!(!moved_dst.exists());
        assert_eq!(fsops::trash_count(&sys), 1);

        // 6. GroupIntoFolder + undo + redo
        let g1 = work.join("g1.txt");
        let g2 = work.join("g2.txt");
        fs::write(&g1, "1").unwrap();
        fs::write(&g2, "2").unwrap();
        let grp = work.join("Bundle");
        fs::create_dir(&grp).unwrap();
        let pairs = vec![
            (g1.clone(), grp.join("g1.txt")),
            (g2.clone(), grp.join("g2.txt")),
        ];
        rename_pairs_cycle_safe(&pairs).unwrap();
        stack.push(UndoAction::GroupIntoFolder {
            folder: grp.clone(),
            moved: pairs,
        });
        assert!(grp.join("g1.txt").exists());
        stack.undo(&sys).unwrap();
        assert!(!grp.exists());
        assert!(g1.exists() && g2.exists());
        stack.redo(&sys).unwrap();
        assert!(grp.join("g1.txt").exists() && grp.join("g2.txt").exists());

        let _ = fs::remove_dir_all(&d);
    }
}
