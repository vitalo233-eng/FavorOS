//! Scripts opened by a double click: `.sh`, `.bash`, `.ps1`, `.bat`, `.cmd` and executable files
//! that start with `#!`. They run in the Terminal (`favor-terminal --script FILE`), where the
//! output and the result stay on screen.
//!
//! A script that came from elsewhere (internet, archive, another device, a removable disk), or
//! whose origin nobody knows, is shown first: see [`origin`]. An answer "do not ask again" is
//! kept as the hash of the file, so a changed file asks again.

use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::apps;
use crate::trust::{self, Store};

/// Where a browser writes the address a file was downloaded from.
const ORIGIN_URL: &str = "user.xdg.origin.url";
const REFERRER_URL: &str = "user.xdg.referrer.url";
/// Received through Device Link (`favor_link::transfer`).
const LINK_ORIGIN: &str = "user.favor.link.origin";
/// Unpacked by Files: the name of the archive.
const ARCHIVE_ORIGIN: &str = "user.favor.archive";
/// Written in the text editor of FavorOS.
const OWN: &str = "user.favor.own";
/// The stream of Windows, as drives of Windows show it.
const ZONE: &str = "user.Zone.Identifier";
/// Copied here by Files from a removable or network disk, or from one where every file is
/// executable: the name of the disk.
const MEDIUM_ORIGIN: &str = "user.favor.medium";
const MARKS: &[&str] = &[ORIGIN_URL, REFERRER_URL, LINK_ORIGIN, ARCHIVE_ORIGIN, MEDIUM_ORIGIN, ZONE, OWN];

const POWERSHELL: &str = "/opt/favoros/powershell/pwsh.exe";
const WINE: &str = "/opt/favoros/runtime/bin/wine";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `#!` decides, bash when there is none.
    Shell,
    PowerShell,
    /// Commands of Windows: `.bat`, `.cmd`.
    Batch,
}

/// What `path` is, `None` for anything that is not a script to run.
pub fn kind(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let by_name = match name.rsplit_once('.').map(|(_, e)| e) {
        Some("sh" | "bash") => Some(Kind::Shell),
        Some("ps1") => Some(Kind::PowerShell),
        Some("bat" | "cmd") => Some(Kind::Batch),
        _ => None,
    };
    let meta = fs::metadata(path).ok().filter(|m| m.is_file())?;
    let start = head(path, 4)?;
    if start.starts_with(b"\x7fELF") {
        return None;
    }
    if by_name.is_some() {
        return by_name;
    }
    let runs = start.starts_with(b"#!") && meta.mode() & 0o111 != 0 && !name.ends_with(".run");
    (runs && apps::is_linux_program(path)).then_some(Kind::Shell)
}

fn head(path: &Path, n: u64) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    fs::File::open(path).ok()?.take(n).read_to_end(&mut v).ok()?;
    Some(v)
}

/// PowerShell and cmd need their programs (not in the image for ARM).
pub fn can_run(kind: Kind) -> bool {
    match kind {
        Kind::Shell => true,
        Kind::PowerShell => Path::new(POWERSHELL).is_file() && Path::new(WINE).exists(),
        Kind::Batch => Path::new(WINE).exists(),
    }
}

/// Program and argument of the `#!` line, taken apart as the kernel does it: the rest of the
/// line after the program is one argument.
fn shebang(start: &[u8]) -> Option<(OsString, Option<OsString>)> {
    let start = start.strip_prefix(b"\xef\xbb\xbf").unwrap_or(start);
    let line = start.strip_prefix(b"#!")?.split(|b| *b == b'\n').next()?;
    let blank = |b: &u8| matches!(b, b' ' | b'\t' | b'\r');
    let from = line.iter().position(|b| !blank(b))?;
    let to = line.iter().rposition(|b| !blank(b))? + 1;
    let line = &line[from..to];
    let (prog, arg) = match line.iter().position(blank) {
        Some(i) => (&line[..i], Some(line[i..].iter().position(|b| !blank(b)).map(|j| &line[i + j..])?)),
        None => (line, None),
    };
    Some((OsStr::from_bytes(prog).into(), arg.map(|a| OsStr::from_bytes(a).into())))
}

fn in_path(name: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

/// `path` as Windows programs of the Terminal see it: `C:\…` inside the common drive, `Z:\…`
/// elsewhere (`FAVOR_UNIX_DRIVE`).
fn windows_path(path: &Path, drive_c: &Path) -> OsString {
    let (letter, rest) = match path.strip_prefix(drive_c) {
        Ok(r) => ("C:\\", r),
        Err(_) => ("Z:\\", path.strip_prefix("/").unwrap_or(path)),
    };
    let mut v = letter.as_bytes().to_vec();
    v.extend(rest.as_os_str().as_bytes().iter().map(|b| if *b == b'/' { b'\\' } else { *b }));
    OsString::from_vec(v)
}

/// The command line that runs the script; the path is always an argument of its own.
pub fn command(path: &Path) -> Option<Vec<OsString>> {
    let path = std::path::absolute(path).ok()?;
    Some(match kind(&path)? {
        Kind::Shell => {
            let mut argv = match shebang(&head(&path, 512)?) {
                Some((prog, arg)) if Path::new(&prog).is_file() => {
                    let mut v = vec![prog];
                    v.extend(arg);
                    v
                }
                // Another place than on the author's system, or a shell that is not installed.
                Some((prog, arg)) => {
                    let name = Path::new(&prog).file_name().unwrap_or_default().to_owned();
                    match in_path(&name) {
                        Some(p) => {
                            let mut v = vec![p.into_os_string()];
                            v.extend(arg);
                            v
                        }
                        None if name.as_bytes().ends_with(b"sh") => vec!["/bin/bash".into()],
                        // Says what is missing.
                        None => vec!["/usr/bin/env".into(), name],
                    }
                }
                None => vec!["/bin/bash".into()],
            };
            argv.push(path.into_os_string());
            argv
        }
        Kind::PowerShell => {
            // Same as «Run with PowerShell» of Windows: the policy asks nothing more.
            let mut argv: Vec<OsString> = [WINE, "powershell.exe", "-NoLogo", "-ExecutionPolicy", "Bypass", "-File"].map(OsString::from).into();
            argv.push(windows_path(&path, &drive_c()));
            argv
        }
        Kind::Batch => vec!["favor-win".into(), "run".into(), path.into_os_string()],
    })
}

fn drive_c() -> PathBuf {
    favor_config::favor_root().join("drive_c")
}

/// Variables for the script: files outside the Windows disks are seen under `Z:`, and the text of
/// a batch file saved in UTF-8 is read as such (cmd takes it for the DOS code page of the country).
pub fn environment(path: &Path) -> Vec<(&'static str, &'static str)> {
    match kind(path) {
        None | Some(Kind::Shell) => vec![],
        // Messages of the Windows layer itself are no output of the script.
        Some(Kind::PowerShell) => vec![("FAVOR_UNIX_DRIVE", "1"), ("WINEDEBUG", "-all")],
        Some(Kind::Batch) => {
            let mut v = vec![("FAVOR_UNIX_DRIVE", "1")];
            if head(path, 1024 * 1024).is_some_and(|b| !b.is_ascii() && std::str::from_utf8(&b).is_ok()) {
                v.push(("FAVOR_OEM_UTF8", "1"));
            }
            v
        }
    }
}

// ───────────────────────────── Origin ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Made on this computer: runs at once.
    Own,
    /// Site it was downloaded from.
    Internet(String),
    /// Name of the archive.
    Archive(String),
    /// Another device of the person.
    Device,
    /// Removable disk or disc image: its folder.
    Medium(String),
    /// Network folder.
    Network(String),
    /// No mark and not marked as executable: a download of a browser that leaves no marks, an
    /// attachment, a file from anywhere.
    Unknown,
}

fn get_mark(path: &Path, name: &str) -> Option<String> {
    let (p, n) = (CString::new(path.as_os_str().as_bytes()).ok()?, CString::new(name).ok()?);
    let mut buf = vec![0u8; 4096];
    // SAFETY: valid C strings and a buffer of the length given.
    let len = unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if len < 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(String::from_utf8_lossy(&buf).trim_matches('\0').trim().to_string())
}

fn set_mark(path: &Path, name: &str, value: &str) {
    let (Ok(p), Ok(n)) = (CString::new(path.as_os_str().as_bytes()), CString::new(name)) else { return };
    // SAFETY: valid C strings and a valid buffer; a disk without attributes refuses, that is fine.
    unsafe { libc::lsetxattr(p.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
}

/// The site of an address, without the name and password that may stand in it.
fn site(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit('@').next().unwrap_or(host);
    host.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// `ZoneId=3` or `4` of Windows is the internet.
fn zone(text: &str) -> Option<String> {
    let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim().strip_prefix('=').map(|v| v.trim().to_string()));
    let id: u32 = get("ZoneId")?.parse().ok()?;
    (id >= 3).then(|| get("HostUrl").or_else(|| get("ReferrerUrl")).map(|u| site(&u)).unwrap_or_default())
}

struct Mount {
    dir: PathBuf,
    fs: String,
    dev: (u32, u32),
}

fn mounts(text: &str) -> Vec<Mount> {
    let plain = |s: &str| {
        let (b, mut v, mut i) = (s.as_bytes(), Vec::new(), 0);
        while i < b.len() {
            match (b[i], b.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok())) {
                (b'\\', Some(c)) => (v.push(c), i += 4).1,
                (c, _) => (v.push(c), i += 1).1,
            }
        }
        PathBuf::from(OsString::from_vec(v))
    };
    text.lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(" - ")?;
            let mut a = a.split(' ');
            let (maj, min) = a.nth(2)?.split_once(':')?;
            Some(Mount { dir: plain(a.nth(1)?), fs: b.split(' ').next()?.into(), dev: (maj.parse().ok()?, min.parse().ok()?) })
        })
        .collect()
}

const NETWORK: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "davfs", "fuse.sshfs", "fuse.rclone", "fuse.gvfsd-fuse", "fuse.davfs2", "fuse.curlftpfs"];
/// Every file is executable there, the bit says nothing.
const NO_EXEC_BIT: &[&str] = &["vfat", "exfat", "ntfs", "ntfs3", "fuseblk", "msdos", "iso9660", "udf", "cifs", "smb3", "9p"];

/// USB, card readers, discs and mounted images.
fn removable(sys: &Path, dev: (u32, u32)) -> bool {
    let Ok(real) = fs::canonicalize(sys.join(format!("dev/block/{}:{}", dev.0, dev.1))) else { return false };
    let disk = if real.join("partition").exists() { real.parent().unwrap_or(&real).to_path_buf() } else { real.clone() };
    let text = real.to_string_lossy();
    let name = disk.file_name().unwrap_or_default().to_string_lossy().into_owned();
    text.contains("/usb") || name.starts_with("loop") || name.starts_with("sr") || name.starts_with("mmcblk") && text.contains("mmc_host")
        && fs::read_to_string(disk.join("device/type")).is_ok_and(|t| t.trim() == "SD")
        || fs::read_to_string(disk.join("removable")).is_ok_and(|t| t.trim() == "1")
}

/// Where the script came from.
pub fn origin(path: &Path) -> Origin {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    origin_in(path, &drive_c(), &mountinfo, Path::new("/sys"))
}

fn origin_in(path: &Path, drive_c: &Path, mountinfo: &str, sys: &Path) -> Origin {
    // A link says nothing about the file it leads to.
    let path = &fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let full = |m: &str| get_mark(path, m).filter(|v| !v.is_empty());
    if let Some(url) = full(ORIGIN_URL).or_else(|| full(REFERRER_URL)) {
        return Origin::Internet(site(&url));
    }
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let stream = full(ZONE).or_else(|| Some(String::from_utf8_lossy(&head(Path::new(&stream), 4096)?).into_owned()));
    if let Some(s) = stream.as_deref().and_then(zone) {
        return Origin::Internet(s);
    }
    if full(LINK_ORIGIN).is_some() {
        return Origin::Device;
    }
    if let Some(name) = full(ARCHIVE_ORIGIN) {
        return Origin::Archive(name);
    }
    if let Some(name) = full(MEDIUM_ORIGIN) {
        return Origin::Medium(name);
    }
    // What programs of Windows installed; the folders of people are like any other.
    if path.strip_prefix(drive_c).is_ok_and(|r| !r.starts_with("Users") && !r.starts_with("users") && r.components().count() > 1) {
        return Origin::Own;
    }
    let list = mounts(mountinfo);
    let mount = mount_of(&list, path);
    let mut bit_counts = true;
    if let Some(m) = mount {
        let place = || m.dir.file_name().unwrap_or(m.dir.as_os_str()).to_string_lossy().into_owned();
        if NETWORK.contains(&m.fs.as_str()) {
            return Origin::Network(place());
        }
        // The system itself may run from a USB disk.
        let system = m.dir == Path::new("/") || m.dir.starts_with("/home") || m.dir.starts_with("/var");
        if !system && removable(sys, m.dev) {
            return Origin::Medium(place());
        }
        bit_counts = !NO_EXEC_BIT.contains(&m.fs.as_str());
    }
    if get_mark(path, OWN).is_some() {
        return Origin::Own;
    }
    let Ok(meta) = fs::metadata(path) else { return Origin::Unknown };
    let of_system = meta.uid() == 0 && meta.mode() & 0o022 == 0 && ["/usr", "/etc", "/opt"].iter().any(|d| path.starts_with(d));
    if of_system || bit_counts && meta.mode() & 0o111 != 0 {
        return Origin::Own;
    }
    Origin::Unknown
}

/// Marks what the text editor made here.
pub fn mark_own(path: &Path) {
    set_mark(path, OWN, "1");
}

/// The marks of `from` for the file that replaces it.
pub fn copy_marks(from: &Path, to: &Path) {
    for m in MARKS {
        if let Some(v) = get_mark(from, m) {
            set_mark(to, m, &v);
        }
    }
}

/// The marks of `from` for its copy `to`. A disk that keeps no marks and calls every file
/// executable would turn anything into a program of one's own, so the copy says which disk it
/// came from.
pub fn mark_copy(from: &Path, to: &Path) {
    copy_marks(from, to);
    let (Ok(a), Ok(b)) = (fs::metadata(from), fs::metadata(to)) else { return };
    if a.dev() != b.dev() && can_run_something(to) {
        let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        mark_disk(from, to, &drive_c(), &mountinfo, Path::new("/sys"));
    }
}

fn mark_disk(from: &Path, to: &Path, drive_c: &Path, mountinfo: &str, sys: &Path) {
    let origin = origin_in(from, drive_c, mountinfo, sys);
    let disk = || {
        let from = fs::canonicalize(from).unwrap_or_default();
        let dir = mount_of(&mounts(mountinfo), &from).map(|m| m.dir.clone()).unwrap_or_default();
        dir.file_name().map_or_else(|| "?".into(), |n| n.to_string_lossy().into_owned())
    };
    match origin {
        Origin::Medium(d) | Origin::Network(d) => set_mark(to, MEDIUM_ORIGIN, &d),
        Origin::Unknown if fs::metadata(from).is_ok_and(|m| m.mode() & 0o111 != 0) => set_mark(to, MEDIUM_ORIGIN, &disk()),
        _ => {}
    }
}

fn mount_of<'a>(list: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    list.iter().filter(|m| path.starts_with(&m.dir)).max_by_key(|m| m.dir.components().count())
}

/// Programs of any system, scripts, and archives that may hold them.
fn can_run_something(path: &Path) -> bool {
    holds_programs(path) || kind(path).is_some() || head(path, 4).is_some_and(|h| h.starts_with(b"\x7fELF") || h.starts_with(b"#!") || h.starts_with(b"MZ"))
}

/// Files that start or hold programs by their name alone: their bit to run says nothing.
fn holds_programs(path: &Path) -> bool {
    const KINDS: &[&str] = &[
        "exe", "msi", "com", "scr", "lnk", "reg", "inf", "msix", "appx", "msixbundle", "appxbundle", "appimage", "run", "desktop", "deb", "rpm", "apk", "apks",
        "xapk", "flatpak", "flatpakref", "zip", "7z", "rar", "cab", "tar", "gz", "tgz", "xz", "bz2", "zst", "iso", "img",
    ];
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| KINDS.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// Marks the programs and scripts unpacked from `archive` into `dir` with where they came from.
pub fn mark_unpacked(dir: &Path, archive: &Path) {
    let url = get_mark(archive, ORIGIN_URL).or_else(|| get_mark(archive, REFERRER_URL)).filter(|u| !u.is_empty());
    let zone = get_mark(archive, ZONE).filter(|z| zone(z).is_some());
    let name = archive.file_name().unwrap_or_default().to_string_lossy().into_owned();
    fn walk(dir: &Path, url: Option<&str>, zone: Option<&str>, name: &str) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let (p, Ok(t)) = (e.path(), e.file_type()) else { continue };
            if t.is_dir() {
                walk(&p, url, zone, name);
            } else if t.is_file() && (e.metadata().is_ok_and(|m| m.mode() & 0o111 != 0) || can_run_something(&p)) {
                // The mark of its own that an archive may carry.
                if let (Ok(c), Ok(n)) = (CString::new(p.as_os_str().as_bytes()), CString::new(OWN)) {
                    // SAFETY: valid C strings.
                    unsafe { libc::lremovexattr(c.as_ptr(), n.as_ptr()) };
                }
                set_mark(&p, ARCHIVE_ORIGIN, name);
                if let Some(u) = url {
                    set_mark(&p, ORIGIN_URL, u);
                }
                if let Some(z) = zone {
                    set_mark(&p, ZONE, z);
                }
            }
        }
    }
    walk(dir, url.as_deref(), zone.as_deref(), &name);
}

// ───────────────────────────── Allowed scripts ─────────────────────────────

/// SHA-256 of the contents.
pub fn hash(path: &Path) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Did the person say "do not ask again" about exactly this content?
pub fn is_allowed(path: &Path) -> bool {
    let store = Store::system();
    trust::FileId::at(path).is_ok_and(|id| trust::is_known(&store, &id)) || hash(path).is_ok_and(|h| trust::is_allowed(&store, &h))
}

pub fn allow(path: &Path) -> io::Result<()> {
    allow_in(&Store::system(), path)
}

fn allow_in(store: &Store, path: &Path) -> io::Result<()> {
    let about = trust::About {
        name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        system: trust::System::Script,
        from: Some(origin(path)),
        publisher: String::new(),
        signature: trust::Signature::Unchecked,
    };
    trust::allow(store, path, &hash(path)?, trust::FileId::at(path)?, about)
}

/// Characters that hide or reorder text as `�`: `photo\u{202e}gpj.exe` must not pass for a picture.
pub fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            c if c.is_control() => '\u{fffd}',
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// First lines to show before the script runs. Characters that hide or reorder text are shown
/// as `�`.
pub fn preview(path: &Path, lines: usize) -> (String, bool) {
    let raw = head(path, 16 * 1024).unwrap_or_default();
    let text = match raw.as_slice() {
        [0xff, 0xfe, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        r => String::from_utf8_lossy(r).into_owned(),
    };
    let mut it = text.lines();
    let shown: Vec<String> = it
        .by_ref()
        .take(lines)
        .map(|l| {
            let l = l.trim_end().replace('\t', "    ");
            let mut s = visible(&l.chars().take(200).collect::<String>());
            if l.chars().count() > 200 {
                s.push('…');
            }
            s
        })
        .collect();
    (shown.join("\n"), it.next().is_some() || raw.len() == 16 * 1024)
}

// ───────────────────────────── Opening ─────────────────────────────

/// Runs the script in the Terminal, which asks first when it has to.
pub fn run(path: &Path) -> io::Result<()> {
    let file = path.to_string_lossy().into_owned();
    // The graphics card chosen for this file; `favor-win` applies it for programs of Windows.
    let argv = if kind(path) == Some(Kind::Shell) { vec![file.clone()] } else { vec!["favor-win".to_string(), file.clone()] };
    apps::user_command(&["favor-terminal", "--script"]).arg(path).envs(apps::gpu_env(&argv, &[file.as_str()], None)).spawn().map(|_| ())
}

/// Opens the script in the program for text.
pub fn edit(path: &Path) -> io::Result<()> {
    if !apps::is_favor_executable(path) {
        let lang = favor_config::Settings::load(&favor_config::favor_root()).locale.language;
        let kind = crate::fsops::kind_of(path, false);
        if let Some(app) = apps::default_app_for_file(&apps::default_desktop_dirs(), &apps::default_mimeapps_path(), path, kind, &lang) {
            if apps::launch_with_app(&app, path).is_ok() {
                return Ok(());
            }
        }
    }
    apps::user_command(&["favor-text"]).arg(path).spawn().map(|_| ())
}

/// A double click on `path`; `None` when it is not a script.
pub fn open(path: &Path) -> Option<io::Result<()>> {
    let kind = kind(path)?;
    let edits = favor_config::Settings::load(&favor_config::favor_root()).apps.scripts_edit;
    Some(if edits || !can_run(kind) { edit(path) } else { run(path) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn put(dir: &Path, name: &str, text: &str, mode: u32) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    fn argv(p: &Path) -> Vec<String> {
        command(p).unwrap().into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn what_is_a_script() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        assert_eq!(kind(&put(d, "a.sh", "echo 1\n", 0o644)), Some(Kind::Shell));
        assert_eq!(kind(&put(d, "A.BASH", "", 0o644)), Some(Kind::Shell));
        assert_eq!(kind(&put(d, "b.ps1", "Get-Date\n", 0o644)), Some(Kind::PowerShell));
        assert_eq!(kind(&put(d, "c.CMD", "ver\n", 0o644)), Some(Kind::Batch));
        assert_eq!(kind(&put(d, "tool", "#!/bin/sh\n", 0o755)), Some(Kind::Shell));
        assert_eq!(kind(&put(d, "tool2", "#!/bin/sh\n", 0o644)), None);
        assert_eq!(kind(&put(d, "notes.txt", "#!/bin/sh\n", 0o755)), None);
        assert_eq!(kind(&put(d, "setup.run", "#!/bin/sh\n", 0o755)), None);
        assert_eq!(kind(&put(d, "elf.sh", "\x7fELF", 0o755)), None);
        fs::create_dir(d.join("dir.sh")).unwrap();
        assert_eq!(kind(&d.join("dir.sh")), None);
        assert_eq!(kind(&d.join("none.sh")), None);
    }

    #[test]
    fn the_first_line_decides() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let p = put(d, "мой 'скрипт' \"1\".sh", "echo 1\n", 0o644);
        assert_eq!(argv(&p), ["/bin/bash", p.to_str().unwrap()]);
        let p = put(d, "a.sh", "#! /usr/bin/env  python3\n", 0o644);
        assert_eq!(argv(&p), ["/usr/bin/env", "python3", p.to_str().unwrap()]);
        let p = put(d, "b.sh", "\u{feff}#!/bin/sh -e -x\r\necho\r\n", 0o644);
        assert_eq!(argv(&p), ["/bin/sh", "-e -x", p.to_str().unwrap()]);
        let p = put(d, "c.sh", "#!/no/such/zzsh\n", 0o644);
        assert_eq!(argv(&p), ["/bin/bash", p.to_str().unwrap()]);
        let p = put(d, "d.sh", "#!/no/such/bash\n", 0o644);
        assert!(argv(&p)[0].ends_with("/bash"));
        let p = put(d, "e.sh", "#!/no/such/zz-lang\n", 0o644);
        assert_eq!(argv(&p), ["/usr/bin/env", "zz-lang", p.to_str().unwrap()]);
        let p = put(d, "f.sh", "#!\n", 0o644);
        assert_eq!(argv(&p)[0], "/bin/bash");
    }

    #[test]
    fn paths_of_windows() {
        let c = Path::new("/var/lib/favoros/drive_c");
        assert_eq!(windows_path(&c.join("Мои/a b.ps1"), c), "C:\\Мои\\a b.ps1");
        assert_eq!(windows_path(Path::new("/tmp/it's.ps1"), c), "Z:\\tmp\\it's.ps1");
    }

    #[test]
    fn marks_tell_where_it_came_from() {
        let t = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let d = t.path();
        let none = Path::new("/none");
        let of = |p: &Path| origin_in(p, none, "", none);
        let p = put(d, "a.sh", "echo\n", 0o644);
        assert_eq!(of(&p), Origin::Unknown);
        assert_eq!(of(&put(d, "x.sh", "echo\n", 0o755)), Origin::Own);
        mark_own(&p);
        if get_mark(&p, OWN).is_none() {
            return; // a disk without attributes
        }
        assert_eq!(of(&p), Origin::Own);
        set_mark(&p, ORIGIN_URL, "https://me:secret@files.example.org/dl/a.sh?token=1");
        assert_eq!(of(&p), Origin::Internet("files.example.org".into()));
        let q = put(d, "b.sh", "echo\n", 0o644);
        copy_marks(&p, &q);
        assert_eq!(of(&q), Origin::Internet("files.example.org".into()));
        let link = d.join("link.sh");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert_eq!(of(&link), Origin::Internet("files.example.org".into()));
        let z = put(d, "z.ps1", "", 0o755);
        fs::write(d.join("z.ps1:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://a.b/c\r\n").unwrap();
        assert_eq!(of(&z), Origin::Internet("a.b".into()));
        assert_eq!(zone("[ZoneTransfer]\r\nZoneId=1\r\n"), None);

        let un = d.join("un");
        fs::create_dir(&un).unwrap();
        let s = put(&un, "run", "#!/bin/sh\n", 0o755);
        let txt = put(&un, "t.txt", "", 0o644);
        mark_own(&s);
        mark_unpacked(&un, &put(d, "pack.zip", "", 0o644));
        assert_eq!(of(&s), Origin::Archive("pack.zip".into()));
        assert_eq!(get_mark(&txt, ARCHIVE_ORIGIN), None);
        let zip = put(d, "net.zip", "", 0o644);
        set_mark(&zip, ORIGIN_URL, "https://x.y/net.zip");
        let exe = put(&un, "Setup.EXE", "MZ", 0o644);
        let inner = put(&un, "more.zip", "", 0o644);
        mark_unpacked(&un, &zip);
        assert_eq!(of(&s), Origin::Internet("x.y".into()));
        assert_eq!(of(&exe), Origin::Internet("x.y".into()));
        assert_eq!(of(&inner), Origin::Internet("x.y".into()));
        assert_eq!(get_mark(&txt, ORIGIN_URL), None);

        // Copying keeps the marks, as moving does.
        crate::fsops::copy_progress(&un, &d.join("copy"), &mut |_| true).unwrap();
        assert_eq!(of(&d.join("copy/Setup.EXE")), Origin::Internet("x.y".into()));
    }

    #[test]
    fn disks_and_folders_of_the_network() {
        let t = tempfile::tempdir().unwrap();
        let d = fs::canonicalize(t.path()).unwrap();
        let usb = d.join("My disk");
        let net = d.join("net");
        let ntfs = d.join("games");
        let c = d.join("drive_c");
        for x in [&usb, &net, &ntfs, &c.join("Program Files"), &c.join("Users")] {
            fs::create_dir_all(x).unwrap();
        }
        let sys = d.join("sys");
        fs::create_dir_all(sys.join("devices/pci0/usb1/sdb/sdb1")).unwrap();
        fs::create_dir_all(sys.join("devices/pci0/ata1/sda")).unwrap();
        fs::create_dir_all(sys.join("dev/block")).unwrap();
        std::os::unix::fs::symlink("../../devices/pci0/usb1/sdb/sdb1", sys.join("dev/block/8:17")).unwrap();
        std::os::unix::fs::symlink("../../devices/pci0/ata1/sda", sys.join("dev/block/8:0")).unwrap();
        let info = format!(
            "1 0 9:1 / / rw - ext4 /dev/md1 rw\n2 1 8:17 / {} rw shared:1 - ext4 /dev/sdb1 rw\n3 1 0:50 / {} rw - cifs //nas/x rw\n4 1 8:0 / {} rw - ntfs3 /dev/sda rw\n",
            usb.display().to_string().replace(' ', "\\040"),
            net.display(),
            ntfs.display()
        );
        let of = |p: PathBuf| origin_in(&p, &c, &info, &sys);
        assert_eq!(of(put(&usb, "a.sh", "", 0o755)), Origin::Medium("My disk".into()));
        assert_eq!(of(put(&net, "a.sh", "", 0o755)), Origin::Network("net".into()));
        assert_eq!(of(put(&ntfs, "a.bat", "", 0o755)), Origin::Unknown);
        assert_eq!(of(put(&d, "a.sh", "", 0o755)), Origin::Own);
        assert_eq!(of(put(&c.join("Program Files"), "a.bat", "", 0o644)), Origin::Own);
        assert_eq!(of(put(&c.join("Users"), "a.bat", "", 0o644)), Origin::Unknown);

        // A copy on the home disk still says which disk it came from: there every file was
        // executable, and here that would mean a program of one's own.
        for (from, disk) in [(&usb, "My disk"), (&net, "net"), (&ntfs, "games")] {
            let (a, b) = (put(from, "tool", "\x7fELF", 0o755), put(&d, &format!("from {disk}"), "\x7fELF", 0o755));
            assert_eq!(of(b.clone()), Origin::Own);
            mark_disk(&a, &b, &c, &info, &sys);
            assert_eq!(of(b), Origin::Medium(disk.into()));
        }
        let (a, b) = (put(&ntfs, "b.exe", "MZ", 0o644), put(&d, "b.exe", "MZ", 0o644));
        mark_disk(&a, &b, &c, &info, &sys);
        assert_eq!((get_mark(&b, MEDIUM_ORIGIN), of(b)), (None, Origin::Unknown));
    }

    /// Whatever happens to a downloaded program on its way, it does not become one of one's own.
    #[test]
    fn the_way_of_a_download() {
        let t = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let d = fs::canonicalize(t.path()).unwrap();
        for (name, start) in [("Setup.exe", "MZ"), ("Setup.msi", "\u{1}"), ("Tool.AppImage", "\x7fELF"), ("tool", "\x7fELF"), ("install.run", "#!/bin/sh"), ("go.sh", "echo")] {
            let dir = d.join(format!("way-{name}"));
            fs::create_dir_all(dir.join("exfat")).unwrap();
            let info = format!("1 0 9:1 / / rw - ext4 /dev/md1 rw\n2 1 8:0 / {} rw - exfat /dev/sda rw\n", dir.join("exfat").display());
            let of = |p: &Path| origin_in(p, Path::new("/none"), &info, Path::new("/none"));
            let net = Origin::Internet("x.y".into());

            let p = put(&dir, name, start, 0o644);
            set_mark(&p, ORIGIN_URL, "https://x.y/z?key=1");
            assert_eq!(of(&p), net, "{name}: downloaded");
            let q = dir.join(format!("new {name}"));
            fs::rename(&p, &q).unwrap();
            assert_eq!(of(&q), net, "{name}: renamed");
            // The person, or a program that starts it, may have made it executable.
            fs::set_permissions(&q, fs::Permissions::from_mode(0o755)).unwrap();
            let copy = dir.join(format!("copy {name}"));
            crate::fsops::copy_progress(&q, &copy, &mut |_| true).unwrap();
            assert_eq!(of(&copy), net, "{name}: copied");

            // To a disk without marks, where everything is executable, and back.
            let there = put(&dir.join("exfat"), name, start, 0o755);
            assert_eq!(of(&there), Origin::Unknown, "{name}: on exFAT");
            let back = put(&dir, &format!("back {name}"), start, 0o755);
            mark_disk(&there, &back, Path::new("/none"), &info, Path::new("/none"));
            assert_eq!(of(&back), Origin::Medium("exfat".into()), "{name}: back from exFAT");

            // Packed by somebody and unpacked here, with and without the bit of its own.
            for mode in [0o644, 0o755] {
                let un = dir.join(format!("un{mode}"));
                fs::create_dir(&un).unwrap();
                let u = put(&un, name, start, mode);
                mark_unpacked(&un, &put(&dir, "pack.zip", "", 0o644));
                assert_eq!(of(&u), Origin::Archive("pack.zip".into()), "{name}: unpacked");
            }

            let link = put(&dir, &format!("link {name}"), start, 0o755);
            set_mark(&link, LINK_ORIGIN, "phone");
            assert_eq!(of(&link), Origin::Device, "{name}: from another device");
            // `cp` and `tar` lose the mark; without the bit to run it is of unknown origin.
            assert_eq!(of(&put(&dir, &format!("cp {name}"), start, 0o644)), Origin::Unknown, "{name}: cp");
        }
    }

    #[test]
    fn a_changed_file_asks_again() {
        let t = tempfile::tempdir().unwrap();
        let store = Store::at(t.path());
        let p = put(t.path(), "a.sh", "echo 1\n", 0o644);
        let allowed = |p: &Path| trust::is_allowed(&store, &hash(p).unwrap());
        assert!(!allowed(&p));
        allow_in(&store, &p).unwrap();
        allow_in(&store, &p).unwrap();
        assert!(allowed(&p));
        assert_eq!(trust::Decisions::own(&store).entries.len(), 1);
        fs::write(&p, "echo 2\n").unwrap();
        assert!(!allowed(&p));
    }

    #[test]
    fn a_batch_file_in_utf8_is_read_as_utf8() {
        let d = tempfile::tempdir().unwrap();
        let utf8 = put(d.path(), "a.bat", "@echo Привет\r\n", 0o644);
        let plain = put(d.path(), "b.cmd", "@echo hi\r\n", 0o644);
        let dos = d.path().join("c.bat");
        fs::write(&dos, b"@echo \x8f\xe0\xa8\xa2\xa5\xe2\r\n").unwrap();
        let has = |p: &Path| environment(p).contains(&("FAVOR_OEM_UTF8", "1"));
        assert!(has(&utf8) && !has(&plain) && !has(&dos));
        assert!(environment(&put(d.path(), "d.sh", "echo Привет\n", 0o644)).is_empty());
    }

    #[test]
    fn preview_hides_nothing() {
        let t = tempfile::tempdir().unwrap();
        let p = put(t.path(), "a.sh", "echo \u{202e}x\x1b[2J\r\n\tb\nc\n", 0o644);
        assert_eq!(preview(&p, 2), ("echo \u{fffd}x\u{fffd}[2J\n    b".into(), true));
        assert_eq!(preview(&p, 9).1, false);
        let u: Vec<u8> = [0xff, 0xfe].into_iter().chain("dir\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        fs::write(&p, u).unwrap();
        assert_eq!(preview(&p, 9).0, "dir");
    }
}
