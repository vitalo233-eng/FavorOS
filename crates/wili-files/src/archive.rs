//! Archive operations:
//! - Compress selected items into a `.zip` archive (using system `zip` / `7z` when present,
//!   or a built-in pure-Rust stored-ZIP writer fallback so compression always works).
//! - Extract `.zip`, `.tar.gz`/`.tgz`, `.tar.xz`, `.tar.bz2`, `.tar.zst`, `.tar`, `.7z`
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
    ] {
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
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String], cwd: Option<&Path>) -> io::Result<CmdResult> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let out = cmd.output()?;
        Ok(CmdResult {
            ok: out.status.success(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Extracts an archive alongside itself into a clean unique folder (or unwraps single root item).
pub fn extract_archive(
    archive_path: &Path,
    runner: &dyn CommandRunner,
    ctrl: Option<&JobControl>,
) -> Result<PathBuf, String> {
    let fmt = detect_archive_format(archive_path)
        .ok_or_else(|| "Unsupported archive format".to_string())?;
    let parent = archive_path
        .parent()
        .ok_or_else(|| "Archive has no parent directory".to_string())?;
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

    let candidates: Vec<(&str, Vec<String>)> = match fmt {
        ArchiveFormat::Zip => vec![
            (
                "unzip",
                vec!["-o".into(), arch_str.clone(), "-d".into(), dest_str.clone()],
            ),
            (
                "7z",
                vec![
                    "x".into(),
                    "-y".into(),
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
                "-xzf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarXz => vec![(
            "tar",
            vec![
                "-xJf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarBz2 => vec![(
            "tar",
            vec![
                "-xjf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::TarZst => vec![(
            "tar",
            vec![
                "--zstd".into(),
                "-xf".into(),
                arch_str.clone(),
                "-C".into(),
                dest_str.clone(),
            ],
        )],
        ArchiveFormat::Tar => vec![(
            "tar",
            vec!["-xf".into(), arch_str.clone(), "-C".into(), dest_str.clone()],
        )],
        ArchiveFormat::SevenZ => vec![
            (
                "7z",
                vec![
                    "x".into(),
                    "-y".into(),
                    format!("-o{dest_str}"),
                    arch_str.clone(),
                ],
            ),
            (
                "7za",
                vec![
                    "x".into(),
                    "-y".into(),
                    format!("-o{dest_str}"),
                    arch_str.clone(),
                ],
            ),
        ],
    };

    let mut last_err = String::from("No extraction tool available");
    for (prog, args) in candidates {
        match runner.run(prog, &args, Some(parent)) {
            Ok(res) if res.ok => {
                if let Some(c) = ctrl {
                    let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                    c.done_bytes
                        .store(total, std::sync::atomic::Ordering::Relaxed);
                }
                return Ok(dest);
            }
            Ok(res) => {
                last_err = if res.stderr.trim().is_empty() {
                    format!("{prog} exited with error")
                } else {
                    res.stderr.trim().to_string()
                };
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                last_err = format!("{prog}: not found");
                continue;
            }
            Err(e) => {
                last_err = format!("{prog}: {e}");
            }
        }
    }

    let _ = fs::remove_dir_all(&dest);
    Err(last_err)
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
    let parent = sources[0]
        .parent()
        .or_else(|| zip_dst.parent())
        .unwrap_or_else(|| Path::new("."));
    let rel_names: Vec<String> = sources
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    if let Some(c) = ctrl {
        c.set_detail(
            zip_dst
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    }

    // Try system `zip -r` first.
    let mut zip_args = vec!["-r".to_string(), zip_dst.to_string_lossy().into_owned()];
    zip_args.extend(rel_names.iter().cloned());
    if let Ok(res) = runner.run("zip", &zip_args, Some(parent)) {
        if res.ok && zip_dst.exists() {
            if let Some(c) = ctrl {
                let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                c.done_bytes
                    .store(total, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(zip_dst.to_path_buf());
        }
    }

    // Try `7z a -tzip`.
    let mut sz_args = vec![
        "a".to_string(),
        "-tzip".to_string(),
        zip_dst.to_string_lossy().into_owned(),
    ];
    sz_args.extend(rel_names.iter().cloned());
    if let Ok(res) = runner.run("7z", &sz_args, Some(parent)) {
        if res.ok && zip_dst.exists() {
            if let Some(c) = ctrl {
                let total = c.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
                c.done_bytes
                    .store(total, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(zip_dst.to_path_buf());
        }
    }

    // Built-in pure-Rust stored-ZIP fallback (standard PKZIP format, universally readable).
    write_stored_zip(sources, zip_dst, ctrl).map_err(|e| e.to_string())?;
    Ok(zip_dst.to_path_buf())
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

        // Local file header (30 bytes + name)
        let mut lfh = Vec::with_capacity(30 + name_bytes.len());
        lfh.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // signature
        lfh.extend_from_slice(&20u16.to_le_bytes()); // version needed
        lfh.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        lfh.extend_from_slice(&0u16.to_le_bytes()); // method 0 = stored
        lfh.extend_from_slice(&0u16.to_le_bytes()); // mod time
        lfh.extend_from_slice(&0u16.to_le_bytes()); // mod date
        lfh.extend_from_slice(&crc.to_le_bytes());
        lfh.extend_from_slice(&size.to_le_bytes());
        lfh.extend_from_slice(&size.to_le_bytes());
        lfh.extend_from_slice(&name_len.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes()); // extra len
        lfh.extend_from_slice(name_bytes);

        out.write_all(&lfh)?;
        out.write_all(&data)?;
        if let Some(c) = ctrl {
            c.add_bytes(data.len() as u64);
        }

        // Central directory entry (46 bytes + name)
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // method 0
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&0u32.to_le_bytes()); // external attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset = offset.saturating_add((lfh.len() + data.len()) as u32);
    }

    let cd_size = central.len() as u32;
    let count = files.len() as u16;
    out.write_all(&central)?;

    // End of central directory record (22 bytes)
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
            // Simulate extraction creating a file inside target dir when extracting.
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
    fn extract_with_mocked_commands_and_fallback() {
        let dir = std::env::temp_dir().join(format!("wili-files-arch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let z = dir.join("photos.zip");
        let tgz = dir.join("backup.tar.gz");
        let s7z = dir.join("pack.7z");
        fs::write(&z, b"PK").unwrap();
        fs::write(&tgz, b"gz").unwrap();
        fs::write(&s7z, b"7z").unwrap();

        // 1. Zip with unzip available
        let mock = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_z = extract_archive(&z, &mock, None).unwrap();
        assert_eq!(out_z, dir.join("photos"));
        assert!(out_z.join("extracted.txt").exists());
        assert_eq!(mock.calls.borrow()[0].0, "unzip");

        // 2. Zip when unzip is missing -> falls back to 7z
        let mock_fb = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: vec!["unzip".into()],
        };
        let out_z2 = extract_archive(&z, &mock_fb, None).unwrap();
        assert_eq!(out_z2, dir.join("photos (2)"));
        assert_eq!(mock_fb.calls.borrow()[0].0, "unzip");
        assert_eq!(mock_fb.calls.borrow()[1].0, "7z");
        assert!(out_z2.join("extracted_7z.txt").exists());

        // 3. tar.gz -> invokes `tar -xzf`
        let mock_tar = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_tar = extract_archive(&tgz, &mock_tar, None).unwrap();
        assert_eq!(out_tar, dir.join("backup"));
        assert_eq!(mock_tar.calls.borrow()[0].0, "tar");
        assert_eq!(mock_tar.calls.borrow()[0].1[0], "-xzf");

        // 4. 7z -> invokes `7z x`
        let mock_7z = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: Vec::new(),
        };
        let out_7z = extract_archive(&s7z, &mock_7z, None).unwrap();
        assert_eq!(out_7z, dir.join("pack"));
        assert_eq!(mock_7z.calls.borrow()[0].0, "7z");

        // 5. Built-in pure-Rust ZIP writer fallback when `zip` & `7z` are missing
        let src_file = dir.join("hello.txt");
        fs::write(&src_file, b"Hello WiLi OS!").unwrap();
        let mock_no_zip = MockRunner {
            calls: RefCell::new(Vec::new()),
            fail_programs: vec!["zip".into(), "7z".into()],
        };
        let zip_out = default_zip_path(&[src_file.clone()], &dir, "Archive");
        compress_to_zip(&[src_file], &zip_out, &mock_no_zip, None).unwrap();
        let zip_bytes = fs::read(&zip_out).unwrap();
        assert_eq!(&zip_bytes[0..4], b"PK\x03\x04");
        assert!(zip_bytes.windows(14).any(|w| w == b"Hello WiLi OS!"));

        let _ = fs::remove_dir_all(&dir);
    }
}
