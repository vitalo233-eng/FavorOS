//! Rotating file logger for `favor-comp` (`/var/log/favor-comp.log`, 1 MiB x 3).

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use tracing_subscriber::fmt::MakeWriter;

/// Default compositor log file path.
pub const DEFAULT_LOG_PATH: &str = "/var/log/favor-comp.log";
/// Maximum size of the active log file before rotation (1 MiB).
pub const MAX_LOG_SIZE_BYTES: u64 = 1024 * 1024;
/// Number of rotated backup files retained (`.1`, `.2`, `.3`).
pub const MAX_LOG_BACKUPS: usize = 3;

/// Size-rotating log file writer keeping up to `max_backups` historical files.
#[derive(Debug)]
pub struct RotatingLogFile {
    path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    current_size: u64,
    file: File,
}

impl RotatingLogFile {
    /// Opens or creates `path`, rotating immediately if the existing file already exceeds `max_bytes`.
    pub fn open(path: PathBuf, max_bytes: u64, max_backups: usize) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let max_bytes = max_bytes.max(1);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut logger = Self {
            path,
            max_bytes,
            max_backups,
            current_size,
            file,
        };
        if logger.current_size >= logger.max_bytes {
            logger.rotate()?;
        }
        Ok(logger)
    }

    /// Shifts `.2 -> .3`, `.1 -> .2`, `base -> .1` and opens a fresh truncated base file.
    fn rotate(&mut self) -> io::Result<()> {
        let _ = self.file.flush();
        if self.max_backups == 0 {
            self.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            self.current_size = 0;
            return Ok(());
        }

        let oldest = backup_path(&self.path, self.max_backups);
        if oldest.exists() {
            let _ = fs::remove_file(&oldest);
        }
        for idx in (1..self.max_backups).rev() {
            let src = backup_path(&self.path, idx);
            let dst = backup_path(&self.path, idx + 1);
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        if self.path.exists() {
            let first_backup = backup_path(&self.path, 1);
            let _ = fs::rename(&self.path, &first_backup);
        }

        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.current_size = 0;
        Ok(())
    }

    #[inline]
    pub fn current_size(&self) -> u64 {
        self.current_size
    }
}

impl Write for RotatingLogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.current_size > 0 && self.current_size.saturating_add(buf.len() as u64) > self.max_bytes
        {
            if let Err(err) = self.rotate() {
                let _ = writeln!(io::stderr(), "favor-comp: log rotation failed: {err}");
            }
        }
        let written = self.file.write(buf)?;
        self.current_size = self.current_size.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Path of rotated backup `index` (`<base>.1`, `<base>.2`, ...).
pub fn backup_path(base: &Path, index: usize) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

/// `tracing_subscriber` `MakeWriter` backed by `RotatingLogFile`.
#[derive(Clone, Debug)]
pub struct RotatingMakeWriter {
    inner: Arc<Mutex<RotatingLogFile>>,
}

impl RotatingMakeWriter {
    pub fn new(file: RotatingLogFile) -> Self {
        Self {
            inner: Arc::new(Mutex::new(file)),
        }
    }
}

pub struct RotatingLogGuard<'a> {
    guard: Option<MutexGuard<'a, RotatingLogFile>>,
}

impl Write for RotatingLogGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.guard.as_mut() {
            Some(file) => file.write(buf),
            None => io::stderr().write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.guard.as_mut() {
            Some(file) => file.flush(),
            None => io::stderr().flush(),
        }
    }
}

impl<'a> MakeWriter<'a> for RotatingMakeWriter {
    type Writer = RotatingLogGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        let guard = match self.inner.lock() {
            Ok(g) => Some(g),
            Err(poisoned) => Some(poisoned.into_inner()),
        };
        RotatingLogGuard { guard }
    }
}

/// Initializes compositor logging to `/var/log/favor-comp.log` (1 MiB x 3 rotation),
/// falling back to stderr if the log file cannot be opened (e.g. unprivileged `--winit` runs).
pub fn init_logging() {
    let filter_spec = std::env::var("FAVOR_COMP_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "info".to_string());

    let env_filter = tracing_subscriber::EnvFilter::try_new(&filter_spec)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    let log_path = std::env::var("FAVOR_COMP_LOG_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_LOG_PATH));

    match RotatingLogFile::open(log_path.clone(), MAX_LOG_SIZE_BYTES, MAX_LOG_BACKUPS) {
        Ok(rot) => {
            tracing_subscriber::fmt()
                .compact()
                .with_ansi(false)
                .with_env_filter(env_filter)
                .with_writer(RotatingMakeWriter::new(rot))
                .init();
        }
        Err(err) => {
            tracing_subscriber::fmt()
                .compact()
                .with_env_filter(env_filter)
                .init();
            tracing::warn!(
                path = %log_path.display(),
                %err,
                "Could not open rotating log file, logging to stderr"
            );
        }
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("favor-comp panic: {info}");
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static LOG_TEST_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_log_dir(label: &str) -> PathBuf {
        let n = LOG_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "favor-comp-log-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn rotates_at_size_limit_and_keeps_three_backups() {
        let dir = temp_log_dir("rotate");
        let base = dir.join("favor-comp.log");
        let mut rot = RotatingLogFile::open(base.clone(), 64, 3).expect("open rotating log");

        // Write five 40-byte chunks: each chunk after the first forces a rotation.
        for i in 1..=5u8 {
            let line = format!("chunk-{i:02}-{}", "x".repeat(30));
            assert_eq!(line.len(), 39);
            writeln!(rot, "{line}").expect("write chunk");
            rot.flush().expect("flush");
        }

        // Active file holds chunk 5; backups .1, .2, .3 hold chunks 4, 3, 2; .4 does not exist.
        assert!(fs::read_to_string(&base).expect("read base").contains("chunk-05"));
        assert!(fs::read_to_string(backup_path(&base, 1))
            .expect("read .1")
            .contains("chunk-04"));
        assert!(fs::read_to_string(backup_path(&base, 2))
            .expect("read .2")
            .contains("chunk-03"));
        assert!(fs::read_to_string(backup_path(&base, 3))
            .expect("read .3")
            .contains("chunk-02"));
        assert!(!backup_path(&base, 4).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopening_oversized_log_rotates_on_startup() {
        let dir = temp_log_dir("reopen");
        let base = dir.join("favor-comp.log");
        fs::write(&base, vec![b'A'; 128]).expect("seed oversized log");

        let mut rot = RotatingLogFile::open(base.clone(), 64, 3).expect("reopen log");
        assert_eq!(rot.current_size(), 0);
        writeln!(rot, "fresh").expect("write fresh");
        rot.flush().expect("flush");

        assert_eq!(fs::read_to_string(&base).expect("read base"), "fresh\n");
        assert_eq!(
            fs::metadata(backup_path(&base, 1)).expect("meta .1").len(),
            128
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
