//! Which processors a package is for. AUR packages list them, and yay without questions builds
//! the others "anyway": a program packed for PCs then installs on a tablet and never starts.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const EM_386: u16 = 3;
const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;

/// The processor's name in a PKGBUILD.
pub const HERE: &str = std::env::consts::ARCH;

pub use favor_config::arch::{program_is_for_pc, translator, TRANSLATOR};

/// Names of the boxes whose programs go through it begin so.
pub const X86: &str = "x86";

pub fn translated(b: &str) -> bool {
    b.starts_with(X86)
}

/// Programs for these processors (as `fit` and `only_foreign` name them) run here all the same.
pub fn can_translate(made_for: &str) -> bool {
    translator() && ["x86", "i686", "i386"].iter().any(|a| made_for.contains(a))
}

/// What the AUR says about a package.
#[derive(Debug, PartialEq)]
pub enum Fit {
    /// Made for this processor, or for any.
    Yes,
    /// Not listed for it, but built from source: often works all the same.
    Maybe,
    /// Not listed for it, and what it unpacks is already built: for these processors.
    No(String),
}

/// `PackageBase` of the AUR's answer about one package.
pub fn package_base(json: &str) -> Option<String> {
    let base = json.split_once("\"PackageBase\":\"")?.1.split_once('"')?.0;
    (!base.is_empty() && base.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.+@".contains(&c))).then(|| base.to_string())
}

/// Reads `.SRCINFO`. One of several packages in it may have its own list of processors.
pub fn fit(srcinfo: &str, pkg: &str, here: &str) -> Fit {
    let (mut all, mut own, mut built) = (vec![], vec![], false);
    let mut section: Option<&str> = None;
    for (key, value) in srcinfo.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
        match key {
            "pkgname" => section = Some(value),
            "arch" if section.is_none() => all.push(value),
            "arch" if section == Some(pkg) => own.push(value),
            k if k == "source" || k.starts_with("source_") => built |= already_built(value),
            _ => {}
        }
    }
    let list = if own.is_empty() { all } else { own };
    // `x86_64_v3` and the like are the same family.
    if list.is_empty() || list.iter().any(|a| *a == "any" || a.starts_with(here)) {
        return Fit::Yes;
    }
    if built || ["-bin", "-appimage"].iter().any(|s| pkg.ends_with(s)) {
        Fit::No(list.iter().map(|a| shown(a)).collect::<Vec<_>>().join(", "))
    } else {
        Fit::Maybe
    }
}

fn already_built(source: &str) -> bool {
    let s = source.to_ascii_lowercase();
    ["amd64", "x86_64", "x86-64", "linux-x64", "linux64"].iter().any(|m| s.contains(m)) || [".deb", ".rpm", ".appimage"].iter().any(|e| s.ends_with(e))
}

fn shown(arch: &str) -> &str {
    match arch {
        "x86_64" => "x86-64",
        "aarch64" => "ARM64",
        a => a,
    }
}

/// The processor of a program: None for libraries, scripts and everything else.
fn program_machine(path: &Path) -> Option<u16> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_file() || m.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let mut h = [0u8; 64];
    f.read_exact(&mut h).ok()?;
    // Little-endian only: FavorOS runs on nothing else.
    if &h[..4] != b"\x7fELF" || h[5] != 1 {
        return None;
    }
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let machine = u16_at(&h, 18);
    match u16_at(&h, 16) {
        2 => return Some(machine),
        3 => {}
        _ => return None,
    }
    // Libraries and today's programs are of one type; a program names its loader (PT_INTERP).
    let (at, size, count) = if h[4] == 2 {
        (u64::from_le_bytes(h[32..40].try_into().ok()?), u16_at(&h, 54), u16_at(&h, 56))
    } else {
        (u64::from(u32::from_le_bytes(h[28..32].try_into().ok()?)), u16_at(&h, 42), u16_at(&h, 44))
    };
    (0..u64::from(count.min(64))).find_map(|i| {
        f.seek(SeekFrom::Start(at.checked_add(i * u64::from(size))?)).ok()?;
        let mut kind = [0u8; 4];
        f.read_exact(&mut kind).ok()?;
        (u32::from_le_bytes(kind) == 3).then_some(machine)
    })
}

fn head<const N: usize>(path: &Path) -> Option<[u8; N]> {
    let mut h = [0u8; N];
    fs::File::open(path).ok()?.read_exact(&mut h).ok()?;
    Some(h)
}

/// A package file for PCs: `kind` is `deb`, `rpm` or `pkg`.
pub fn package_is_for_pc(path: &Path, kind: &str) -> bool {
    match kind {
        "deb" => deb_architecture(path).is_some_and(|a| ["amd64", "i386"].contains(&a.as_str())),
        // The lead of an rpm: a mark, then the family of processors, 1 for all of x86. Packages for
        // any processor carry the number of the computer they were made on: their name tells.
        "rpm" => {
            let any = path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".noarch.rpm"));
            !any && matches!(head::<10>(path), Some(h) if h[..4] == [0xed, 0xab, 0xee, 0xdb] && h[8..10] == [0, 1])
        }
        _ => path.file_name().is_some_and(|n| n.to_string_lossy().contains("-x86_64.pkg.tar")),
    }
}

/// The system has no dpkg. A .deb is an `ar`: members with a head of 60 bytes, padded to even.
fn deb_architecture(path: &Path) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(8)).ok()?;
    for _ in 0..8 {
        let mut h = [0u8; 60];
        f.read_exact(&mut h).ok()?;
        let size: u64 = std::str::from_utf8(&h[48..58]).ok()?.trim().parse().ok()?;
        let name = std::str::from_utf8(&h[..16]).ok()?.trim().trim_end_matches('/');
        let Some(packed) = name.strip_prefix("control.tar") else {
            f.seek(SeekFrom::Current(i64::try_from(size + size % 2).ok()?)).ok()?;
            continue;
        };
        let mut data = vec![];
        f.take(size.min(16 << 20)).read_to_end(&mut data).ok()?;
        let unpack = match packed {
            ".gz" => "-z",
            ".xz" => "-J",
            ".zst" => "--zstd",
            _ => "--no-auto-compress",
        };
        let mut tar = Command::new("tar")
            .args([unpack, "--wildcards", "-xOf", "-", "*control"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut to = tar.stdin.take()?;
        let feed = std::thread::spawn(move || to.write_all(&data));
        let out = tar.wait_with_output().ok()?;
        let _ = feed.join();
        return String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix("Architecture:")).map(|a| a.trim().to_string());
    }
    None
}

/// All programs among `files` of a box are for another processor: its name.
pub fn only_foreign(root: &Path, files: &[String], here: &str) -> Option<&'static str> {
    let mut foreign = None;
    for m in files.iter().filter(|f| !f.ends_with('/')).filter_map(|f| program_machine(&root.join(f.trim_start_matches('/')))) {
        match (m, here) {
            (EM_X86_64 | EM_386, "x86_64") | (EM_AARCH64, "aarch64") => return None,
            (EM_X86_64, _) => foreign = Some("x86-64"),
            (EM_AARCH64, _) => foreign = Some("ARM64"),
            (EM_386, _) => foreign = foreign.or(Some("x86")),
            _ => {}
        }
    }
    foreign
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLICER: &str = "pkgbase = slicer-bin\n\tpkgver = 2.0\n\tarch = x86_64\n\tsource = https://example.org/Slicer_linux-v2.deb\n\npkgname = slicer-bin\n";

    #[test]
    fn what_is_packed_for_pcs_is_not_for_a_tablet() {
        assert_eq!(fit(SLICER, "slicer-bin", "aarch64"), Fit::No("x86-64".into()));
        assert_eq!(fit(SLICER, "slicer-bin", "x86_64"), Fit::Yes);
        // The name alone does not tell: the file it unpacks does.
        assert_eq!(fit(&SLICER.replace("slicer-bin", "slicer"), "slicer", "aarch64"), Fit::No("x86-64".into()));
        let source = "pkgbase = tool\n\tarch = x86_64\n\tsource = https://example.org/tool-1.0.tar.gz\n\npkgname = tool\n";
        assert_eq!(fit(source, "tool", "aarch64"), Fit::Maybe);
        let both = "pkgbase = code-bin\n\tarch = x86_64\n\tarch = aarch64\n\tsource_x86_64 = c_amd64.deb\n\tsource_aarch64 = c_arm64.deb\n\npkgname = code-bin\n";
        assert_eq!(fit(both, "code-bin", "aarch64"), Fit::Yes);
        let split = "pkgbase = x\n\tarch = x86_64\n\tsource = x.deb\n\npkgname = x\n\npkgname = x-data\n\tarch = any\n";
        assert_eq!(fit(split, "x-data", "aarch64"), Fit::Yes);
        assert_eq!(fit(split, "x", "aarch64"), Fit::No("x86-64".into()));
        assert_eq!(fit("", "x", "aarch64"), Fit::Yes);
    }

    #[test]
    fn the_base_of_a_package_comes_from_the_answer() {
        assert_eq!(package_base(r#"{"results":[{"Name":"a","PackageBase":"a-base","X":1}]}"#).as_deref(), Some("a-base"));
        assert_eq!(package_base(r#"{"results":[{"PackageBase":"../x&y"}]}"#), None);
        assert_eq!(package_base(r#"{"results":[]}"#), None);
    }

    #[test]
    fn package_files_for_pcs_are_recognized() {
        let t = tempfile::tempdir().unwrap();
        let put = |name: &str, data: &[u8]| {
            let p = t.path().join(name);
            fs::write(&p, data).unwrap();
            p
        };
        let lead = |arch: u8| [0xed, 0xab, 0xee, 0xdb, 3, 0, 0, 0, 0, arch, b'x'];
        assert!(package_is_for_pc(&put("happ.rpm", &lead(1)), "rpm"));
        assert!(!package_is_for_pc(&put("happ.aarch64.rpm", &lead(19)), "rpm"));
        assert!(!package_is_for_pc(&put("fonts.noarch.rpm", &lead(1)), "rpm"));
        for (arch, pc) in [("amd64", true), ("arm64", false), ("all", false)] {
            put("control", format!("Package: t\nArchitecture: {arch}\nVersion: 1\n").as_bytes());
            let packed = Command::new("tar").args(["-czf", "-", "-C"]).arg(t.path()).arg("./control").output().unwrap().stdout;
            let mut deb = b"!<arch>\n".to_vec();
            for (name, data) in [("debian-binary", b"2.0\n".to_vec()), ("control.tar.gz", packed)] {
                deb.extend(format!("{name:<16}{:<32}{:<10}`\n", "0", data.len()).bytes());
                deb.extend(&data);
                deb.extend(std::iter::repeat(b'\n').take(data.len() % 2));
            }
            assert_eq!(package_is_for_pc(&put("t.deb", &deb), "deb"), pc, "{arch}");
        }
        assert!(package_is_for_pc(Path::new("yay-12-1-x86_64.pkg.tar.zst"), "pkg"));
        assert!(!package_is_for_pc(Path::new("yay-12-1-any.pkg.tar.zst"), "pkg"));
        assert!(program_is_for_pc(&put("Tool.AppImage", &elf(3, EM_X86_64, true))));
        assert!(!program_is_for_pc(&put("tool", &elf(3, EM_AARCH64, true))) && !program_is_for_pc(&put("t.sh", b"#!/bin/sh")));
    }

    fn elf(kind: u16, machine: u16, interp: bool) -> Vec<u8> {
        let mut h = vec![0u8; 64 + 56];
        h[..6].copy_from_slice(b"\x7fELF\x02\x01");
        h[16..18].copy_from_slice(&kind.to_le_bytes());
        h[18..20].copy_from_slice(&machine.to_le_bytes());
        h[32..40].copy_from_slice(&64u64.to_le_bytes());
        h[54..56].copy_from_slice(&56u16.to_le_bytes());
        h[56..58].copy_from_slice(&1u16.to_le_bytes());
        h[64..68].copy_from_slice(&(if interp { 3u32 } else { 1 }).to_le_bytes());
        h
    }

    #[test]
    fn programs_for_another_processor_are_told_from_libraries() {
        let root = tempfile::tempdir().unwrap();
        let put = |name: &str, data: &[u8]| {
            let p = root.path().join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, data).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            format!("/{name}")
        };
        let script = put("usr/bin/slicer", b"#!/bin/sh\nexec /opt/slicer/slicer\n");
        let main = put("opt/slicer/slicer", &elf(3, EM_X86_64, true));
        // A library the recipe compiled on the tablet itself says nothing about the program.
        let lib = put("opt/slicer/fix.so", &elf(3, EM_AARCH64, false));
        let files = vec!["/opt/slicer/".to_string(), script.clone(), main, lib.clone()];
        assert_eq!(only_foreign(root.path(), &files, "aarch64"), Some("x86-64"));
        assert_eq!(only_foreign(root.path(), &files, "x86_64"), None);
        assert_eq!(only_foreign(root.path(), &[script, lib], "aarch64"), None);
        // A helper for this processor among them: the package knows it.
        let own = put("opt/slicer/slicer-arm", &elf(2, EM_AARCH64, false));
        assert_eq!(only_foreign(root.path(), &[files, vec![own]].concat(), "aarch64"), None);
    }
}
