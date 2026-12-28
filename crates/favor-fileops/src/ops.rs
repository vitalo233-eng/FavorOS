//! Background long-running file operations (Nautilus style) with circular toolbar progress,
//! speed (bytes/s), ETA, pause/resume, per-job cancellation, and interactive conflict resolution
//! ("Replace / Skip / Keep both" + "Apply to all").

use crate::fsops;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Skip,
    KeepBoth,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct ConflictInfo {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub name: String,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_modified: Option<SystemTime>,
    pub dst_modified: Option<SystemTime>,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
    Duplicate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Paused,
    WaitingConflict,
    Done,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub id: u64,
    pub title: String,
    pub detail: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: f64,
    pub eta_secs: Option<u64>,
    pub progress: f32,
    pub status: JobStatus,
    pub error: Option<String>,
    pub kind: JobKind,
    /// Time since start (wall clock): only operations that last are shown in the sidebar.
    pub elapsed: Duration,
    /// Time since it ended (done, failed or cancelled).
    pub finished_ago: Option<Duration>,
    /// Where the result is (folder copied into, folder unpacked, archive made).
    pub dest: Option<PathBuf>,
}

/// What a job does (its icon and wording).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JobKind {
    #[default]
    Copy,
    Move,
    Extract,
    Compress,
    Delete,
}

/// Shared control block for a single background job (pause/resume/cancel).
pub struct JobControl {
    pub id: u64,
    pub title: String,
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    pause_cv: Condvar,
    pub done_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    state: Mutex<JobMutable>,
}

struct JobMutable {
    detail: String,
    status: JobStatus,
    started_at: Instant,
    paused_total: Duration,
    pause_started: Option<Instant>,
    error: Option<String>,
    kind: JobKind,
    finished_at: Option<Instant>,
    dest: Option<PathBuf>,
}

impl JobControl {
    pub fn new(id: u64, title: String, total_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            id,
            title,
            cancelled: AtomicBool::new(false),
            paused: Mutex::new(false),
            pause_cv: Condvar::new(),
            done_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(total_bytes.max(1)),
            state: Mutex::new(JobMutable {
                detail: String::new(),
                status: JobStatus::Running,
                started_at: Instant::now(),
                paused_total: Duration::ZERO,
                pause_started: None,
                error: None,
                kind: JobKind::Copy,
                finished_at: None,
                dest: None,
            }),
        })
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut p) = self.paused.lock() {
            *p = false;
            self.pause_cv.notify_all();
        }
        if let Ok(mut st) = self.state.lock() {
            st.status = JobStatus::Cancelled;
            st.finished_at.get_or_insert_with(Instant::now);
        }
    }

    pub fn set_kind(&self, kind: JobKind) {
        if let Ok(mut st) = self.state.lock() {
            st.kind = kind;
        }
    }

    pub fn set_dest(&self, dest: PathBuf) {
        if let Ok(mut st) = self.state.lock() {
            st.dest = Some(dest);
        }
    }

    pub fn toggle_pause(&self) {
        if let Ok(mut p) = self.paused.lock() {
            *p = !*p;
            let now_paused = *p;
            if let Ok(mut st) = self.state.lock() {
                if now_paused {
                    st.status = JobStatus::Paused;
                    st.pause_started = Some(Instant::now());
                } else {
                    if let Some(ps) = st.pause_started.take() {
                        st.paused_total += ps.elapsed();
                    }
                    st.status = JobStatus::Running;
                }
            }
            if !now_paused {
                self.pause_cv.notify_all();
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.lock().map(|p| *p).unwrap_or(false)
    }

    /// Blocks while paused; returns `false` if cancelled.
    pub fn wait_if_paused(&self) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let Ok(mut p) = self.paused.lock() else {
            return !self.is_cancelled();
        };
        while *p && !self.is_cancelled() {
            p = match self.pause_cv.wait(p) {
                Ok(g) => g,
                Err(_) => return false,
            };
        }
        !self.is_cancelled()
    }

    pub fn set_detail(&self, detail: String) {
        if let Ok(mut st) = self.state.lock() {
            st.detail = detail;
        }
    }

    pub fn set_status(&self, status: JobStatus, error: Option<String>) {
        if let Ok(mut st) = self.state.lock() {
            st.status = status;
            if error.is_some() {
                st.error = error;
            }
            if matches!(status, JobStatus::Done | JobStatus::Failed | JobStatus::Cancelled) {
                st.finished_at.get_or_insert_with(Instant::now);
            }
        }
    }

    pub fn add_bytes(&self, n: u64) {
        self.done_bytes.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> JobSnapshot {
        let done = self.done_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed).max(1);
        let mut kind = JobKind::Copy;
        let mut elapsed = Duration::ZERO;
        let mut finished_ago = None;
        let mut dest = None;
        let (detail, status, elapsed_active, error) = match self.state.lock() {
            Ok(st) => {
                let mut paused = st.paused_total;
                if let Some(ps) = st.pause_started {
                    paused += ps.elapsed();
                }
                kind = st.kind;
                elapsed = st.finished_at.unwrap_or_else(Instant::now).duration_since(st.started_at);
                finished_ago = st.finished_at.map(|t| t.elapsed());
                dest = st.dest.clone();
                let active = st.started_at.elapsed().saturating_sub(paused);
                (st.detail.clone(), st.status, active, st.error.clone())
            }
            Err(_) => (String::new(), JobStatus::Failed, Duration::ZERO, None),
        };
        let progress = match status {
            JobStatus::Done => 1.0,
            _ => (done as f64 / total as f64).clamp(0.0, 1.0) as f32,
        };
        let secs = elapsed_active.as_secs_f64();
        let speed_bps = if secs > 0.15 && done > 0 {
            done as f64 / secs
        } else {
            0.0
        };
        let eta_secs = if speed_bps > 1.0 && total > done && status == JobStatus::Running {
            Some(((total - done) as f64 / speed_bps).ceil() as u64)
        } else {
            None
        };
        JobSnapshot {
            id: self.id,
            title: self.title.clone(),
            detail,
            done_bytes: done,
            total_bytes: total,
            speed_bps,
            eta_secs,
            progress,
            status,
            error,
            kind,
            elapsed,
            finished_ago,
            dest,
        }
    }
}

/// Result of a transfer batch, including completed `(src, dst)` pairs for Undo recording.
#[derive(Debug, Clone)]
pub struct TransferOutcome {
    pub completed_pairs: Vec<(PathBuf, PathBuf)>,
    pub skipped: usize,
    pub cancelled: bool,
    pub error: Option<String>,
}

/// Runs a copy, move, or duplicate transfer with pause/resume, cancel, byte progress,
/// and interactive conflict resolution (`ask_conflict` returns `(choice, apply_to_all)`).
pub fn execute_transfer<F>(
    sources: &[PathBuf],
    dest_dir: &Path,
    mode: TransferMode,
    ctrl: &JobControl,
    mut ask_conflict: F,
) -> TransferOutcome
where
    F: FnMut(ConflictInfo) -> (ConflictChoice, bool),
{
    let mut completed_pairs = Vec::new();
    let mut skipped = 0usize;
    let mut sticky_choice: Option<ConflictChoice> = None;

    for src in sources {
        if !ctrl.wait_if_paused() {
            return TransferOutcome {
                completed_pairs,
                skipped,
                cancelled: true,
                error: None,
            };
        }
        let Some(name_os) = src.file_name() else {
            continue;
        };
        let name = name_os.to_string_lossy().into_owned();
        ctrl.set_detail(name.clone());

        if mode == TransferMode::Move && src.parent() == Some(dest_dir) {
            continue;
        }
        let canon_src = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
        let canon_dir = fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
        if canon_dir.starts_with(&canon_src) && mode != TransferMode::Duplicate {
            return TransferOutcome {
                completed_pairs,
                skipped,
                cancelled: false,
                error: Some(format!("{name}: cannot copy/move folder into itself")),
            };
        }

        let mut replacing: Option<PathBuf> = None;
        let mut target = if mode == TransferMode::Duplicate {
            fsops::unique_name(dest_dir, &name)
        } else {
            dest_dir.join(&name)
        };

        if mode != TransferMode::Duplicate && fs::symlink_metadata(&target).is_ok() {
            let choice = if let Some(c) = sticky_choice {
                c
            } else {
                let s_meta = fs::symlink_metadata(src).ok();
                let d_meta = fs::symlink_metadata(&target).ok();
                ctrl.set_status(JobStatus::WaitingConflict, None);
                let (c, apply_all) = ask_conflict(ConflictInfo {
                    src: src.clone(),
                    dst: target.clone(),
                    name: name.clone(),
                    src_size: s_meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    dst_size: d_meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    src_modified: s_meta.and_then(|m| m.modified().ok()),
                    dst_modified: d_meta.and_then(|m| m.modified().ok()),
                    is_dir: src.is_dir(),
                });
                ctrl.set_status(JobStatus::Running, None);
                if apply_all && c != ConflictChoice::Cancel {
                    sticky_choice = Some(c);
                }
                c
            };

            match choice {
                ConflictChoice::Skip => {
                    skipped += 1;
                    let sz = fsops::tree_size(src);
                    ctrl.add_bytes(sz);
                    continue;
                }
                ConflictChoice::KeepBoth => {
                    target = fsops::unique_name(dest_dir, &name);
                }
                ConflictChoice::Replace => {
                    // Replacing a file with itself: nothing to do (and nothing to lose).
                    if fs::canonicalize(src).ok().is_some_and(|a| fs::canonicalize(&target).ok() == Some(a)) {
                        skipped += 1;
                        continue;
                    }
                    // The old one goes only once the new one is complete next to it.
                    replacing = Some(target.clone());
                    target = dest_dir.join(format!(".{name}.favor-part-{}", std::process::id()));
                    let _ = fsops::remove_any(&target);
                }
                ConflictChoice::Cancel => {
                    ctrl.cancel();
                    return TransferOutcome {
                        completed_pairs,
                        skipped,
                        cancelled: true,
                        error: None,
                    };
                }
            }
        }

        let res = match mode {
            TransferMode::Move => move_with_control(src, &target, ctrl),
            TransferMode::Copy | TransferMode::Duplicate => copy_with_control(src, &target, ctrl),
        };
        let res = match (res, replacing.take()) {
            (Ok(()), Some(old)) => {
                let swapped = fsops::remove_any(&old).and_then(|_| fs::rename(&target, &old));
                match swapped {
                    Ok(()) => {
                        target = old;
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            (Err(e), Some(_)) => {
                let _ = fsops::remove_any(&target);
                Err(e)
            }
            (r, None) => r,
        };
        match res {
            Ok(()) => completed_pairs.push((src.clone(), target)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                let _ = fsops::remove_any(&target);
                return TransferOutcome {
                    completed_pairs,
                    skipped,
                    cancelled: true,
                    error: None,
                };
            }
            Err(e) => {
                return TransferOutcome {
                    completed_pairs,
                    skipped,
                    cancelled: false,
                    error: Some(format!("{name}: {e}")),
                };
            }
        }
    }

    TransferOutcome {
        completed_pairs,
        skipped,
        cancelled: false,
        error: None,
    }
}

fn move_with_control(src: &Path, dst: &Path, ctrl: &JobControl) -> io::Result<()> {
    if !ctrl.wait_if_paused() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if fs::rename(src, dst).is_ok() {
        let sz = fsops::tree_size(dst);
        ctrl.add_bytes(sz);
        return Ok(());
    }
    if !fsops::may_take_away(src) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    copy_with_control(src, dst, ctrl)?;
    fsops::remove_any(src)?;
    Ok(())
}

fn copy_with_control(src: &Path, dst: &Path, ctrl: &JobControl) -> io::Result<()> {
    if !ctrl.wait_if_paused() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let link = fs::read_link(src)?;
        std::os::unix::fs::symlink(link, dst)?;
        fsops::adopt_parent_owner(dst);
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        fsops::adopt_parent_owner(dst);
        for e in fs::read_dir(src)?.flatten() {
            copy_with_control(&e.path(), &dst.join(e.file_name()), ctrl)?;
        }
        return Ok(());
    }
    let mut r = fs::File::open(src)?;
    let mut w = fs::File::create(dst)?;
    fsops::adopt_parent_owner(dst);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if !ctrl.wait_if_paused() {
            drop(w);
            let _ = fs::remove_file(dst);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        ctrl.add_bytes(n as u64);
    }
    let _ = w.set_permissions(meta.permissions());
    crate::scripts::mark_copy(src, dst);
    Ok(())
}

/// Formats a speed in bytes/sec with localized units (e.g. `142,5 MB/s`).
pub fn format_speed(bps: f64, units: &[&str; 5], per_sec: &str, decimal: char) -> String {
    if bps < 1.0 {
        return String::new();
    }
    format!(
        "{}{}",
        fsops::human_size_localized(bps as u64, units, decimal),
        per_sec
    )
}

/// Formats an ETA duration in seconds (`12 s`, `2 m 15 s`, `1 h 5 m`).
pub fn format_eta(secs: u64, s_unit: &str, m_unit: &str, h_unit: &str) -> String {
    if secs < 60 {
        format!("{secs} {s_unit}")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m} {m_unit}")
        } else {
            format!("{m} {m_unit} {s} {s_unit}")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h} {h_unit} {m} {m_unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "favor-fileops-ops-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn replace_keeps_the_old_file_when_the_copy_fails() {
        let d = tmp("replace-fail");
        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        // A source that cannot be read: the copy fails after the choice.
        let s1 = src.join("a.txt");
        fs::write(&s1, "NEW").unwrap();
        fs::write(dst.join("a.txt"), "OLD").unwrap();
        let unreadable = unsafe { libc::geteuid() } != 0;
        if unreadable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&s1, fs::Permissions::from_mode(0o000)).unwrap();
            let ctrl = JobControl::new(1, "Copy".into(), 15);
            let out = execute_transfer(&[s1.clone()], &dst, TransferMode::Copy, &ctrl, |_| (ConflictChoice::Replace, false));
            assert!(out.error.is_some());
            assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "OLD");
            assert_eq!(fs::read_dir(&dst).unwrap().count(), 1, "no part file left");
            fs::set_permissions(&s1, fs::Permissions::from_mode(0o644)).unwrap();
        }
        // Replacing a file with itself keeps it.
        let ctrl = JobControl::new(2, "Copy".into(), 15);
        let out = execute_transfer(&[dst.join("a.txt")], &dst, TransferMode::Copy, &ctrl, |_| (ConflictChoice::Replace, false));
        assert!(out.error.is_none());
        assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "OLD");
    }

    #[test]
    fn conflicts_replace_skip_keep_both_and_apply_to_all() {
        let d = tmp("conflicts");
        let src = d.join("src");
        let dst = d.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let s1 = src.join("a.txt");
        let s2 = src.join("b.txt");
        let s3 = src.join("c.txt");
        fs::write(&s1, "NEW_A").unwrap();
        fs::write(&s2, "NEW_B").unwrap();
        fs::write(&s3, "NEW_C").unwrap();

        fs::write(dst.join("a.txt"), "OLD_A").unwrap();
        fs::write(dst.join("b.txt"), "OLD_B").unwrap();
        fs::write(dst.join("c.txt"), "OLD_C").unwrap();

        let ctrl = JobControl::new(1, "Copy".into(), 15);
        let mut prompts = 0usize;
        let out = execute_transfer(
            &[s1.clone(), s2.clone(), s3.clone()],
            &dst,
            TransferMode::Copy,
            &ctrl,
            |info| {
                prompts += 1;
                match info.name.as_str() {
                    "a.txt" => (ConflictChoice::Replace, false),
                    "b.txt" => (ConflictChoice::Skip, false),
                    _ => (ConflictChoice::KeepBoth, false),
                }
            },
        );
        assert_eq!(prompts, 3);
        assert_eq!(out.skipped, 1);
        assert_eq!(out.completed_pairs.len(), 2);
        assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "NEW_A");
        assert_eq!(fs::read_to_string(dst.join("b.txt")).unwrap(), "OLD_B");
        assert_eq!(fs::read_to_string(dst.join("c.txt")).unwrap(), "OLD_C");
        assert_eq!(fs::read_to_string(dst.join("c (2).txt")).unwrap(), "NEW_C");

        let ctrl2 = JobControl::new(2, "Copy2".into(), 15);
        let mut prompts2 = 0usize;
        let out2 = execute_transfer(&[s1, s2, s3], &dst, TransferMode::Copy, &ctrl2, |_| {
            prompts2 += 1;
            (ConflictChoice::Skip, true)
        });
        assert_eq!(prompts2, 1);
        assert_eq!(out2.skipped, 3);
        assert!(out2.completed_pairs.is_empty());

        let _ = fs::remove_dir_all(&d);
    }
}
