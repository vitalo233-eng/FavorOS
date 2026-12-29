//! Archive operations:
//! - Compress selected items into a `.zip` archive (using system `zip` / `7z` when present,
//!   or a built-in pure-Rust stored-ZIP writer fallback so compression always works).
//! - Extract `.zip`, `.tar.gz`/`.tgz`, `.tar.xz`, `.tar.bz2`, `.tar.zst`, `.tar`, `.7z`, and with 7z
//!   `.rar`, `.cab`, `.arj`, `.lzh`/`.lha` and single `.gz`/`.xz`/`.bz2`/`.zst`/`.lzma`/`.Z` files
//!   alongside the archive with progress reporting and an injectable `CommandRunner`
//!   for unit testing with mocked commands.

use crate::fsops;
use crate::ops::JobControl;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarGz,
    TarXz,
    TarBz2,
    TarZst,
    Tar,
    SevenZ,
}

/// Archives other than `.7z` that 7z unpacks (after the `.tar.*` forms, which tar takes).
const SEVEN_ZIP_EXTS: &[&str] =
    &[".rar", ".cab", ".arj", ".lzh", ".lha", ".gz", ".xz", ".bz2", ".zst", ".lzma", ".z"];

/// Detects supported extractable archive formats from a filename.
pub fn detect_archive_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        Some(ArchiveFormat::TarXz)
    } else if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        Some(ArchiveFormat::TarBz2)
    } else if name.ends_with(".tar.zst") {
        Some(ArchiveFormat::TarZst)
    } else if name.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else if name.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if name.ends_with(".7z") {
        Some(ArchiveFormat::SevenZ)
    } else if SEVEN_ZIP_EXTS.iter().any(|e| name.ends_with(e) && name.len() > e.len()) {
        // RAR, CAB, ARJ, LHA and single compressed files: the system's 7z unpacks them all.
        Some(ArchiveFormat::SevenZ)
    } else {
        None
    }
}

/// Strips compound archive extensions (`foo.tar.gz` -> `foo`, `bar.zip` -> `bar`).
pub fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Archive".into());
    let lower = name.to_ascii_lowercase();
    for ext in [
        ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".txz", ".tbz2", ".tar", ".zip",
        ".7z",
    ]
    .into_iter()
    .chain(SEVEN_ZIP_EXTS.iter().copied())
    {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name
}

/// Computes default zip filename for compressing `sources` in `dest_dir`.
pub fn default_zip_path(sources: &[PathBuf], dest_dir: &Path, fallback_stem: &str) -> PathBuf {
    let stem = if sources.len() == 1 {
        let p = &sources[0];
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| fallback_stem.to_string());
        let cut = fsops::rename_stem_selection_bytes(&name, p.is_dir());
        name[..cut].to_string()
    } else {
        dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_stem.to_string())
    };
    fsops::unique_name(dest_dir, &format!("{stem}.zip"))
}

/// Output of an external command invocation.
#[derive(Debug, Clone)]
pub struct CmdResult {
    pub ok: bool,
    pub stderr: String,
}

/// Abstraction over `std::process::Command` so archive extraction/compression can be tested
/// deterministically with mocked commands.
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[String], cwd: Option<&Path>) -> io::Result<CmdResult>;

    /// Like [`run`](Self::run) for a job the user watches: progress, pause and cancel. A
    /// cancelled job ends with `ErrorKind::Interrupted`.
    fn run_job(&self, program: &str, args: &[String], cwd: Option<&Path>, _job: Option<&JobControl>) -> io::Result<CmdResult> {
        self.run(program, args, cwd)
    }
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String], cwd: Option<&Path>) -> io::Result<CmdResult> {
        let mut cmd = Command::new(program);
        crate::unpriv::like_this_thread(&mut cmd).args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output()?;
        Ok(CmdResult {
            ok: out.status.success(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Progress is what the tool has read so far (`rchar` in `/proc/<pid>/io`): the archive
    /// when unpacking, the files when packing — like libarchive's progress in Nautilus, for any
    /// tool. Pause stops the process (SIGSTOP), cancel kills it.
    fn run_job(&self, program: &str, args: &[String], cwd: Option<&Path>, job: Option<&JobControl>) -> io::Result<CmdResult> {
        use std::io::Read;
        use std::sync::atomic::Ordering;
        let Some(job) = job else { return self.run(program, args, cwd) };
        let mut cmd = Command::new(program);
        crate::unpriv::like_this_thread(&mut cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn()?;
        let pid = child.id() as libc::pid_t;
        let mut err_pipe = child.stderr.take();
        let err_reader = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = err_pipe.as_mut() {
                let _ = e.read_to_string(&mut s);
            }
            s
        });
        let total = job.total_bytes.load(Ordering::Relaxed).max(1);
        let mut stopped = false;
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break st;
            }
            if job.is_cancelled() {
                if stopped {
                    // SAFETY: signalling our own child.
                    unsafe { libc::kill(pid, libc::SIGCONT) };
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let paused = job.is_paused();
            if paused != stopped {
                // SAFETY: signalling our own child.
                unsafe { libc::kill(pid, if paused { libc::SIGSTOP } else { libc::SIGCONT }) };
                stopped = paused;
            }
            if let Some(read) = read_rchar(pid) {
                // Never "done" before the tool says so.
                job.done_bytes.store(read.min(total - total / 100), Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        };
        Ok(CmdResult { ok: status.success(), stderr: err_reader.join().unwrap_or_default() })
    }
}

/// Bytes a process has read so far (`rchar` in `/proc/<pid>/io`).
fn read_rchar(pid: libc::pid_t) -> Option<u64> {
    let io = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    io.lines().find_map(|l| l.strip_prefix("rchar:")).and_then(|v| v.trim().parse().ok())
}

/// What an archive unpacked by root must not keep: set-uid/set-gid bits, device nodes and
/// pipes, and root as the owner of files in someone's folder. Everything becomes the folder
/// owner's; links are changed themselves, never what they point at.
fn tidy_extracted(dir: &Path, owner: (u32, u32)) {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        let ft = m.file_type();
        if !(ft.is_file() || ft.is_dir() || ft.is_symlink()) {
            let _ = fs::remove_file(&p);
            continue;
        }
        if !ft.is_symlink() && m.permissions().mode() & 0o7000 != 0 {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(m.permissions().mode() & 0o777));
        }
        if let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) {
            // SAFETY: lchown(2) on an entry of the folder we just unpacked into.
            unsafe { libc::lchown(c.as_ptr(), owner.0, owner.1) };
        }
        if ft.is_dir() {
            tidy_extracted(&p, owner);
        }
    }
    if let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) {
        // SAFETY: as above, the folder itself.
        unsafe { libc::lchown(c.as_ptr(), owner.0, owner.1) };
    }
}

/// Extracts an archive alongside itself into a clean unique folder.
pub fn extract_archive(
    archive_path: &Path,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    extract_archive_into(archive_path, None, None, runner, ctrl)
}

/// The archive is locked: ask for its password and try again.
pub const PASSWORD_NEEDED: &str = "password-needed";
/// The password given does not open it.
pub const PASSWORD_WRONG: &str = "password-wrong";

/// Unpacks into a new folder named after the archive, inside `into` (or next to the archive),
/// opening a locked ZIP or 7Z with `password`. A locked archive without (or with a wrong)
/// password fails with [`PASSWORD_NEEDED`] (or [`PASSWORD_WRONG`]).
pub fn extract_archive_into(
    archive_path: &Path,
    into: Option<&Path>,
    password: Option<&str>,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    let fmt = detect_archive_format(archive_path)
        .ok_or_else(|| "Unsupported archive format".to_string())?;
    let parent = match into {
        Some(d) => d,
        None => archive_path
            .parent()
            .ok_or_else(|| "Archive has no parent directory".to_string())?,
    };
    let password = password.filter(|p| !p.is_empty());
    let stem = archive_stem(archive_path);
    let dest = fsops::unique_name(parent, &stem);
    fs::create_dir_all(&dest).map_err(|e| e.to_string())?;

    if let Some(c) = ctrl {
        c.set_detail(
            archive_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        if !c.wait_if_paused() {
            let _ = fs::remove_dir_all(&dest);
            return Err("cancelled".into());
        }
    }

    let arch_str = archive_path.to_string_lossy().into_owned();
    let dest_str = dest.to_string_lossy().into_owned();
    // 7z never stops to ask: a locked archive without a password fails at once (-p- would
    // be "no password"; a dummy one gives the same "Wrong password" answer).
    let pw_arg = format!("-p{}", password.unwrap_or("-"));

    let candidates: Vec<(&str, Vec<String>)> = match fmt {
        ArchiveFormat::Zip => vec![
            (
                "unzip",
                {
                    let mut a: Vec<String> = vec!["-o".into()];
                    // unzip does not ask either: an empty password just fails.
                    a.extend(["-P".into(), password.unwrap_or("").to_string()]);
                    a.extend([arch_str.clone(), "-d".into(), dest_str.clone()]);
                    a
                },
            ),
            (
                "7z",
                vec![
                    "x".into(),
                    "-y".into(),
                    pw_arg.clone(),
                    format!("-o{dest_str}"),
                    arch_str.clone(),
                ],
            ),
            (
                "bsdtar",
                vec!["-xf".into(), arch_str.clone(), "-C".into(), dest_str.clone()],
            ),
        ],
        ArchiveFormat::TarGz => vec![(
            "tar",
            vec![
                "--no-same-owner".into(),
                "--no-same-permissions".into(),
                "-xzf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarXz => vec![(
            "tar",
            vec![
                "--no-same-owner".into(),
                "--no-same-permissions".into(),
                "-xJf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarBz2 => vec![(
            "tar",
            vec![
                "--no-same-owner".into(),
                "--no-same-permissions".into(),
                "-xjf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarZst => vec![(
            "tar",
            vec![
                "--no-same-owner".into(),
                "--no-same-permissions".into(),
                "--zstd".into(),
                "-xf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::Tar => vec![(
            "tar",
            vec![
                "--no-same-owner".into(),
                "--no-same-permissions".into(),
                "-xf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::SevenZ => vec![
            (
                "7z",
                vec![
                    "x".into(),
                    "-y".into(),
                    pw_arg.clone(),
                    format!("-o{dest_str}"),
                    arch_str.clone(),
                ],
            ),
            (
                "7za",
                vec![
                    "x".into(),
                    "-y".into(),
                    pw_arg.clone(),
                    format!("-o{dest_str}"),
                    arch_str.clone(),
                ],
            ),
        ],
    };

    let mut last_err = String::from("No extraction tool available");
    let mut tool_ran = false;
    for (prog, args) in candidates {
        match runner.run_job(prog, &args, Some(parent), ctrl) {
            Ok(res) if res.ok => {
                if let Some(c) = ctrl {
                    let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                    c.done_bytes
                        .store(total, std::sync::atomic::Ordering::Relaxed);
                }
                {
                    use std::os::unix::fs::MetadataExt;
                    let owner = fs::metadata(parent).map(|m| (m.uid(), m.gid())).unwrap_or((0, 0));
                    tidy_extracted(&dest, owner);
                    crate::scripts::mark_unpacked(&dest, archive_path);
                }
                return Ok(dest);
            }
            Ok(res) => {
                tool_ran = true;
                last_err = if res.stderr.trim().is_empty() {
                    format!("{prog} exited with error")
                } else {
                    res.stderr.trim().to_string()
                };
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A missing fallback tool does not hide why the one that ran failed.
                if !tool_ran {
                    last_err = format!("{prog}: not found");
                }
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                let _ = fs::remove_dir_all(&dest);
                return Err("cancelled".into());
            }
            Err(e) => {
                last_err = format!("{prog}: {e}");
            }
        }
    }

    let _ = fs::remove_dir_all(&dest);
    let l = last_err.to_lowercase();
    if l.contains("password") || l.contains("encrypted") {
        return Err(if password.is_some() { PASSWORD_WRONG } else { PASSWORD_NEEDED }.into());
    }
    Err(last_err)
}

/// Makes the archive under a hidden name beside `dst` and gives it its own name once it is whole:
/// until then nobody can take half of it into a letter or a chat.
fn when_whole(dst: &Path, make: impl FnOnce(&Path) -> Result<PathBuf, String>) -> Result<PathBuf, String> {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // The ending stays: zip and 7z add their own to a name without it.
    let name = dst.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = [".tar.xz", ".7z"].into_iter().find(|e| name.ends_with(e)).unwrap_or(".zip");
    let part = dst.with_file_name(format!(".favor-pack-{}-{n}{ext}", std::process::id()));
    let _ = fs::remove_file(&part);
    let made = make(&part).and_then(|_| fs::rename(&part, dst).map_err(|e| e.to_string()));
    if made.is_err() {
        let _ = fs::remove_file(&part);
    }
    made.map(|()| dst.to_path_buf())
}

/// Compresses `sources` into `zip_dst`. Tries system `zip` / `7z`, and falls back to a built-in
/// pure-Rust stored-ZIP writer so compression never fails due to missing external tools.
pub fn compress_to_zip(
    sources: &[PathBuf],
    zip_dst: &Path,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    if sources.is_empty() {
        return Err("Nothing to compress".into());
    }
    if let Some(c) = ctrl {
        c.set_detail(zip_dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    }
    when_whole(zip_dst, |part| write_zip(sources, part, runner, ctrl))
}

fn write_zip(sources: &[PathBuf], zip_dst: &Path, runner: &dyn CommandRunner, ctrl: Option<&JobControl>) -> Result<PathBuf, String> {
    let parent = sources[0]
        .parent()
        .or_else(|| zip_dst.parent())
        .unwrap_or_else(|| Path::new("."));
    let rel_names: Vec<String> = sources
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        // "./" first: a file named "-T…" or "-TT=cmd" is a name, not an option of zip or 7z.
        .map(|n| format!("./{n}"))
        .collect();

    let mut zip_args = vec!["-r".to_string(), zip_dst.to_string_lossy().into_owned()];
    zip_args.extend(rel_names.iter().cloned());
    let zip_run = runner.run_job("zip", &zip_args, Some(parent), ctrl);
    if zip_run.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::Interrupted) {
        let _ = fs::remove_file(zip_dst);
        return Err("cancelled".into());
    }
    if let Ok(res) = zip_run {
        if res.ok && zip_dst.exists() {
            crate::fsops::adopt_parent_owner(zip_dst);
            if let Some(c) = ctrl {
                let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                c.done_bytes
                    .store(total, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(zip_dst.to_path_buf());
        }
    }

    let mut sz_args = vec![
        "a".to_string(),
        "-tzip".to_string(),
        zip_dst.to_string_lossy().into_owned(),
    ];
    sz_args.extend(rel_names.iter().cloned());
    let sz_run = runner.run_job("7z", &sz_args, Some(parent), ctrl);
    if sz_run.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::Interrupted) {
        let _ = fs::remove_file(zip_dst);
        return Err("cancelled".into());
    }
    if let Ok(res) = sz_run {
        if res.ok && zip_dst.exists() {
            crate::fsops::adopt_parent_owner(zip_dst);
            if let Some(c) = ctrl {
                let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                c.done_bytes
                    .store(total, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(zip_dst.to_path_buf());
        }
    }

    write_stored_zip(sources, zip_dst, ctrl).map_err(|e| e.to_string())?;
    crate::fsops::adopt_parent_owner(zip_dst);
    Ok(zip_dst.to_path_buf())
}

/// What "Compress…" makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackFormat {
    Zip,
    SevenZ,
    TarXz,
}

impl PackFormat {
    pub fn ext(self) -> &'static str {
        match self {
            PackFormat::Zip => ".zip",
            PackFormat::SevenZ => ".7z",
            PackFormat::TarXz => ".tar.xz",
        }
    }

    /// ZIP and 7Z can be locked with a password (AES-256); tar.xz cannot.
    pub fn takes_password(self) -> bool {
        self != PackFormat::TarXz
    }
}

/// Packs `sources` into `dst` as `format`, locked with `password` when one is given (ZIP and
/// 7Z: AES-256; 7Z also hides the file names). Without a password a ZIP is made as before.
pub fn compress_as(
    sources: &[PathBuf],
    dst: &Path,
    format: PackFormat,
    password: Option<&str>,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    let password = password.filter(|p| !p.is_empty() && format.takes_password());
    if format == PackFormat::Zip && password.is_none() {
        return compress_to_zip(sources, dst, runner, ctrl);
    }
    if sources.is_empty() {
        return Err("Nothing to compress".into());
    }
    if let Some(c) = ctrl {
        c.set_detail(dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    }
    when_whole(dst, |part| write_as(sources, part, format, password, runner, ctrl))
}

fn write_as(
    sources: &[PathBuf],
    dst: &Path,
    format: PackFormat,
    password: Option<&str>,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    let parent = sources[0].parent().or_else(|| dst.parent()).unwrap_or_else(|| Path::new("."));
    let names: Vec<String> = sources
        .iter()
        .filter_map(|p| p.file_name().map(|n| format!("./{}", n.to_string_lossy())))
        .collect();
    let out = dst.to_string_lossy().into_owned();
    let (program, args) = match format {
        PackFormat::TarXz => {
            let mut a = vec!["-cJf".to_string(), out, "--".to_string()];
            a.extend(names);
            ("tar", a)
        }
        PackFormat::Zip | PackFormat::SevenZ => {
            let mut a = vec!["a".to_string(), if format == PackFormat::Zip { "-tzip" } else { "-t7z" }.to_string()];
            if let Some(pw) = password {
                a.push(format!("-p{pw}"));
                a.push(if format == PackFormat::Zip { "-mem=AES256" } else { "-mhe=on" }.to_string());
            }
            a.push(out);
            a.push("--".to_string());
            a.extend(names);
            ("7z", a)
        }
    };
    let run = runner.run_job(program, &args, Some(parent), ctrl);
    match run {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            let _ = fs::remove_file(dst);
            Err("cancelled".into())
        }
        Err(e) => Err(format!("{program}: {e}")),
        Ok(res) if res.ok && dst.exists() => {
            crate::fsops::adopt_parent_owner(dst);
            if let Some(c) = ctrl {
                let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                c.done_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(dst.to_path_buf())
        }
        Ok(res) => {
            let _ = fs::remove_file(dst);
            let msg = res.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            Err(if msg.is_empty() { format!("{program} failed") } else { msg })
        }
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn collect_zip_entries(base_prefix: &str, path: &Path, out: &mut Vec<(String, PathBuf)>) {
    if path.is_dir() {
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                let rel = if base_prefix.is_empty() {
                    name
                } else {
                    format!("{base_prefix}/{name}")
                };
                collect_zip_entries(&rel, &p, out);
            }
        }
    } else if path.is_file() {
        out.push((base_prefix.to_string(), path.to_path_buf()));
    }
}

/// Pure-Rust stored (method 0) PKZIP writer for zero-dependency fallback compression.
pub fn write_stored_zip(
    sources: &[PathBuf],
    zip_dst: &Path,
    ctrl: Option<&JobControl>,
) -> io::Result<()> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for s in sources {
        let name = s
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        collect_zip_entries(&name, s, &mut files);
    }

    let mut out = fs::File::create(zip_dst)?;
    let mut central: Vec<u8> = Vec::new();
    let mut offset = 0u32;

    for (rel, path) in &files {
        if let Some(c) = ctrl {
            if !c.wait_if_paused() {
                drop(out);
                let _ = fs::remove_file(zip_dst);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            c.set_detail(rel.clone());
        }
        let data = fs::read(path)?;
        let crc = crc32_ieee(&data);
        let size = data.len() as u32;
        let name_bytes = rel.as_bytes();
        let name_len = name_bytes.len() as u16;

        let mut lfh = Vec::with_capacity(30 + name_bytes.len());
        lfh.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        lfh.extend_from_slice(&20u16.to_le_bytes());
        lfh.extend_from_slice(&0x0800u16.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes());
        lfh.extend_from_slice(&crc.to_le_bytes());
        lfh.extend_from_slice(&size.to_le_bytes());
        lfh.extend_from_slice(&size.to_le_bytes());
        lfh.extend_from_slice(&name_len.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes());
        lfh.extend_from_slice(name_bytes);

        out.write_all(&lfh)?;
        out.write_all(&data)?;
        if let Some(c) = ctrl {
            c.add_bytes(data.len() as u64);
        }

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset = offset.saturating_add((lfh.len() + data.len()) as u32);
    }

    let cd_size = central.len() as u32;
    let count = files.len() as u16;
    out.write_all(&central)?;

    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    eocd.extend_from_slice(&count.to_le_bytes());
    eocd.extend_from_slice(&count.to_le_bytes());
    eocd.extend_from_slice(&cd_size.to_le_bytes());
    eocd.extend_from_slice(&offset.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    out.write_all(&eocd)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
        fail_programs: Vec<String>,
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[String], _cwd: Option<&Path>) -> io::Result<CmdResult> {
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            if self.fail_programs.iter().any(|p| p == program) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "mock missing"));
            }
            if let Some(d_idx) = args.iter().position(|a| a == "-d" || a == "-C") {
                if let Some(dir) = args.get(d_idx + 1) {
                    let _ = fs::write(Path::new(dir).join("extracted.txt"), "ok");
                }
            } else if let Some(o_arg) = args.iter().find(|a| a.starts_with("-o")) {
                let dir = &o_arg[2..];
                let _ = fs::write(Path::new(dir).join("extracted_7z.txt"), "ok");
            }
            Ok(CmdResult {
                ok: true,
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn compress_as_7z_and_tar_xz_with_a_password_round_trip() {
        let have = |p: &str| Command::new(p).arg("--help").output().is_ok();
        if !have("7z") || !have("tar") {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("favor-pack-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src/sub")).unwrap();
        fs::write(tmp.join("src/a.txt"), b"hello").unwrap();
        fs::write(tmp.join("src/sub/-b.txt"), b"world").unwrap();
        let srcs = vec![tmp.join("src")];
        for (fmt, pw) in [(PackFormat::SevenZ, Some("pw1")), (PackFormat::Zip, Some("pw2")), (PackFormat::TarXz, None)] {
            let dst = tmp.join(format!("out{}", fmt.ext()));
            compress_as(&srcs, &dst, fmt, pw, &SystemRunner, None).unwrap();
            assert!(dst.metadata().unwrap().len() > 0);
            if let Some(pw) = pw {
                // Locked: the wrong password does not open it, the right one does.
                let bad = Command::new("7z").args(["t", "-pnope"]).arg(&dst).output().unwrap();
                assert!(!bad.status.success());
                let good = Command::new("7z").args(["t", &format!("-p{pw}")]).arg(&dst).output().unwrap();
                assert!(good.status.success(), "{}", String::from_utf8_lossy(&good.stdout));
                // Unpacking asks for it, tells a wrong one apart, and opens with the right one.
                let into = tmp.join(format!("x{}", fmt.ext()));
                fs::create_dir_all(&into).unwrap();
                assert_eq!(extract_archive_into(&dst, Some(&into), None, &SystemRunner, None).unwrap_err(), PASSWORD_NEEDED);
                assert_eq!(extract_archive_into(&dst, Some(&into), Some("bad"), &SystemRunner, None).unwrap_err(), PASSWORD_WRONG);
                let out = extract_archive_into(&dst, Some(&into), Some(pw), &SystemRunner, None).unwrap();
                assert_eq!(fs::read(out.join("src/sub/-b.txt")).unwrap(), b"world");
            } else {
                let list = Command::new("tar").arg("-tJf").arg(&dst).output().unwrap();
                assert!(String::from_utf8_lossy(&list.stdout).contains("sub/-b.txt"));
            }
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_archive_has_its_name_only_when_it_is_whole() {
        struct Watch<'a>(&'a Path, Result<(), io::ErrorKind>, RefCell<bool>);
        impl CommandRunner for Watch<'_> {
            fn run(&self, _p: &str, args: &[String], _d: Option<&Path>) -> io::Result<CmdResult> {
                let out = args.iter().map(Path::new).find(|p| p.is_absolute()).unwrap();
                assert!(out.file_name().unwrap().to_string_lossy().starts_with(".favor-pack-"));
                fs::write(out, b"half")?;
                assert!(!self.0.exists());
                *self.2.borrow_mut() = true;
                self.1.map_err(io::Error::from)?;
                Ok(CmdResult { ok: true, stderr: String::new() })
            }
        }
        let dir = std::env::temp_dir().join(format!("favor-pack-whole-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.txt"), b"a").unwrap();
        for f in [PackFormat::Zip, PackFormat::SevenZ, PackFormat::TarXz] {
            let dst = dir.join(format!("out{}", f.ext()));
            for (end, left) in [(Err(io::ErrorKind::Interrupted), 1), (Ok(()), 2)] {
                let w = Watch(&dst, end, RefCell::new(false));
                assert_eq!(compress_as(&[dir.join("a.txt")], &dst, f, None, &w, None).is_ok(), end.is_ok());
                assert!(*w.2.borrow());
                assert_eq!(dst.exists(), end.is_ok());
                assert_eq!(fs::read_dir(&dir).unwrap().count(), left, "nothing half made stays");
            }
            fs::remove_file(&dst).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_archive_7z_unpacks_is_recognised() {
        let f = |n: &str| detect_archive_format(Path::new(n));
        for n in ["game.rar", "Setup.CAB", "old.arj", "a.lzh", "a.lha", "notes.txt.gz", "dump.xz", "x.bz2", "x.zst", "x.lzma", "x.Z"] {
            assert_eq!(f(n), Some(ArchiveFormat::SevenZ), "{n}");
        }
        assert_eq!(f("backup.tar.gz"), Some(ArchiveFormat::TarGz));
        assert_eq!(f("backup.tar.zst"), Some(ArchiveFormat::TarZst));
        assert_eq!(f(".gz"), None);
        assert_eq!(f("photo.jpg"), None);
        assert_eq!(archive_stem(Path::new("Мой архив.rar")), "Мой архив");
        assert_eq!(archive_stem(Path::new("notes.txt.gz")), "notes.txt");
    }

    #[test]
    fn extract_with_mocked_commands_and_fallback() {
        let dir = std::env::temp_dir().join(format!("favor-fileops-arch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let z = dir.join("photos.zip");
        let tgz = dir.join("backup.tar.gz");
        let s7z = dir.join("pack.7z");
        fs::write(&z, b"PK").unwrap();
        fs::write(&tgz, b"gz").unwrap();
        fs::write(&s7z, b"7z").unwrap();

        let mock = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_z = extract_archive(&z, &mock, None).unwrap();
        assert_eq!(out_z, dir.join("photos"));
        assert!(out_z.join("extracted.txt").exists());
        assert_eq!(mock.calls.borrow()[0].0, "unzip");

        let mock_fb = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: vec!["unzip".into()],
        };
        let out_z2 = extract_archive(&z, &mock_fb, None).unwrap();
        assert_eq!(out_z2, dir.join("photos (2)"));
        assert_eq!(mock_fb.calls.borrow()[0].0, "unzip");
        assert_eq!(mock_fb.calls.borrow()[1].0, "7z");
        assert!(out_z2.join("extracted_7z.txt").exists());

        let mock_tar = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_tar = extract_archive(&tgz, &mock_tar, None).unwrap();
        assert_eq!(out_tar, dir.join("backup"));
        assert_eq!(mock_tar.calls.borrow()[0].0, "tar");
        assert_eq!(mock_tar.calls.borrow()[0].1[2], "-xzf");

        let mock_7z = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_7z = extract_archive(&s7z, &mock_7z, None).unwrap();
        assert_eq!(out_7z, dir.join("pack"));
        assert_eq!(mock_7z.calls.borrow()[0].0, "7z");

        let src_file = dir.join("hello.txt");
        fs::write(&src_file, b"Hello FavorOS!").unwrap();
        let mock_no_zip = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: vec!["zip".into(), "7z".into()],
        };
        let zip_out = default_zip_path(std::slice::from_ref(&src_file), &dir, "Archive");
        compress_to_zip(&[src_file], &zip_out, &mock_no_zip, None).unwrap();
        let zip_bytes = fs::read(&zip_out).unwrap();
        assert_eq!(&zip_bytes[0..4], b"PK\x03\x04");
        assert!(zip_bytes.windows(14).any(|w| w == b"Hello FavorOS!"));

        let _ = fs::remove_dir_all(&dir);
    }
}
