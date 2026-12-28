//! What a package tells about itself, shown before it is installed. Read as the desktop user and
//! only read: no script of the package runs. Whoever made the package wrote it, so it is shown as
//! "stated in the package", never as checked.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use favor_fileops::unpriv::as_session_user;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Info {
    pub name: String,
    pub version: String,
    pub summary: String,
    pub author: String,
    pub signature: Signature,
}

/// Of an Android package. Of the others nothing is claimed: they carry none that says who made them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Signature {
    #[default]
    NotChecked,
    None,
    Damaged,
    Intact,
    /// Intact, and the installed program has the same one.
    AsInstalled,
    /// Android will refuse to update the installed program with this one.
    NotAsInstalled,
}

pub fn read(path: &Path) -> Info {
    let n = path.to_string_lossy().to_lowercase();
    let info = if n.ends_with(".deb") {
        deb(path)
    } else if n.ends_with(".rpm") {
        rpm(path)
    } else if n.contains(".pkg.tar") {
        arch(path)
    } else {
        android(path)
    };
    let mut i = info.unwrap_or_default();
    for (s, most) in [(&mut i.name, 80), (&mut i.version, 60), (&mut i.summary, 200), (&mut i.author, 120)] {
        *s = favor_fileops::scripts::visible(s).trim().chars().take(most).collect();
    }
    i
}

const LIMIT: u64 = 16 << 20;

fn run(cmd: &mut Command, input: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut child = as_session_user(cmd)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    std::thread::scope(|s| {
        if let (Some(data), Some(mut pipe)) = (input, child.stdin.take()) {
            // It may stop reading once it has what it needs.
            s.spawn(move || pipe.write_all(data));
        }
        if let Some(o) = child.stdout.take() {
            let _ = o.take(LIMIT).read_to_end(&mut out);
        }
    });
    let _ = child.kill();
    let _ = child.wait();
    (!out.is_empty()).then_some(out)
}

/// `name <mail>` without the address.
fn person(s: &str) -> String {
    let name = s.split('<').next().unwrap_or_default().trim().trim_matches('"').trim();
    if name.is_empty() { s.trim().trim_matches(['<', '>']) } else { name }.to_string()
}

fn deb(path: &Path) -> Option<Info> {
    let mut f = File::open(path).ok()?;
    let mut magic = [0; 8];
    f.read_exact(&mut magic).ok()?;
    (&magic == b"!<arch>\n").then_some(())?;
    // Members of `ar`: a head of 60 bytes, contents, a byte to make the length even.
    for _ in 0..8 {
        let mut head = [0; 60];
        f.read_exact(&mut head).ok()?;
        let name = std::str::from_utf8(&head[..16]).ok()?.trim().trim_end_matches('/').to_string();
        let size: u64 = std::str::from_utf8(&head[48..58]).ok()?.trim().parse().ok()?;
        if let Some(kind) = name.strip_prefix("control.tar") {
            let mut data = Vec::new();
            (&mut f).take(size.min(LIMIT)).read_to_end(&mut data).ok()?;
            let unpack: &[&str] = match kind {
                "" => &[],
                ".gz" => &["-z"],
                ".xz" => &["-J"],
                ".zst" => &["--zstd"],
                _ => return None,
            };
            // Both ways of writing the name are used.
            let one = |n: &str| run(Command::new("tar").args(unpack).args(["-xOf", "-", n]), Some(&data));
            return Some(control(&String::from_utf8_lossy(&one("./control").or_else(|| one("control"))?)));
        }
        f.seek(SeekFrom::Current(i64::try_from(size + size % 2).ok()?)).ok()?;
    }
    None
}

fn control(text: &str) -> Info {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')).unwrap_or_default().trim().to_string();
    Info { name: get("Package"), version: get("Version"), summary: get("Description"), author: person(&get("Maintainer")), ..Default::default() }
}

fn arch(path: &Path) -> Option<Info> {
    let out = run(Command::new("tar").args(["--occurrence=1", "-xOf"]).arg(path).arg(".PKGINFO"), None)?;
    let text = String::from_utf8_lossy(&out);
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(" = ")).unwrap_or_default().trim().to_string();
    let author = Some(person(&get("packager"))).filter(|a| a != "Unknown Packager").unwrap_or_default();
    Some(Info { name: get("pkgname"), version: get("pkgver"), summary: get("pkgdesc"), author, ..Default::default() })
}

fn rpm(path: &Path) -> Option<Info> {
    let mut f = File::open(path).ok()?;
    let mut lead = [0; 96];
    f.read_exact(&mut lead).ok()?;
    lead.starts_with(&[0xed, 0xab, 0xee, 0xdb]).then_some(())?;
    // The first of the two headers holds digests; it is padded to 8 bytes.
    let (index, data) = rpm_header(&mut f)?;
    let long = 16 + index.len() + data.len();
    f.seek(SeekFrom::Current((long.next_multiple_of(8) - long) as i64)).ok()?;
    let (index, data) = rpm_header(&mut f)?;
    let number = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let get = |tag: u32| {
        let e = index.chunks_exact(16).find(|e| number(e) == tag && matches!(number(&e[4..]), 6 | 8 | 9))?;
        let text = data.get(number(&e[8..]) as usize..)?;
        Some(String::from_utf8_lossy(text.split(|b| *b == 0).next()?).into_owned()).filter(|s| !s.is_empty())
    };
    let author = get(1011).or_else(|| get(1015)).map(|a| person(&a)).unwrap_or_default();
    Some(Info { name: get(1000)?, version: get(1001).unwrap_or_default(), summary: get(1004).unwrap_or_default(), author, ..Default::default() })
}

fn rpm_header(f: &mut File) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut head = [0; 16];
    f.read_exact(&mut head).ok()?;
    head.starts_with(&[0x8e, 0xad, 0xe8]).then_some(())?;
    let size = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as u64;
    let (count, bytes) = (size(8) * 16, size(12));
    (count <= LIMIT && bytes <= 8 * LIMIT).then_some(())?;
    let mut part = |n: u64| {
        let mut v = Vec::new();
        f.take(n).read_to_end(&mut v).ok()?;
        (v.len() as u64 == n).then_some(v)
    };
    Some((part(count)?, part(bytes)?))
}

fn android(path: &Path) -> Option<Info> {
    // It knows the programs that are installed, and opens the file as the user by itself.
    let out = Command::new("favor-droid").arg("check").arg(path).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    checked(&out.stdout)
}

fn checked(json: &[u8]) -> Option<Info> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let get = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let signature = match (v["signature"].as_str()?, v["installed"].as_str()) {
        ("none", _) => Signature::None,
        ("damaged", _) => Signature::Damaged,
        ("intact", None) => Signature::Intact,
        ("intact", Some("same")) => Signature::AsInstalled,
        ("intact", Some(_)) => Signature::NotAsInstalled,
        _ => Signature::NotChecked,
    };
    Some(Info { name: get("label"), version: get("version"), summary: get("package"), author: get("author"), signature })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar(dir: &Path, name: &str, text: &str, pack: &str) -> Vec<u8> {
        std::fs::write(dir.join(name), text).unwrap();
        Command::new("tar").current_dir(dir).args([pack, "-cf", "-", &format!("./{name}")]).output().unwrap().stdout
    }

    #[test]
    fn debian() {
        let d = tempfile::tempdir().unwrap();
        let text = "Package: good\nVersion: 1.2-3\nMaintainer: Good Maker <a@example.com>\nDescription: Does good\n more\n";
        for (ext, pack) in [(".gz", "-z"), (".xz", "-J"), (".zst", "--zstd")] {
            let control = tar(d.path(), "control", text, pack);
            let mut f = b"!<arch>\n".to_vec();
            for (n, data) in [("debian-binary", b"2.0\n".to_vec()), (&*format!("control.tar{ext}"), control)] {
                f.extend(format!("{n:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 100644, data.len()).bytes());
                f.extend(&data);
                f.extend(vec![b'\n'; data.len() % 2]);
            }
            let p = d.path().join("a.deb");
            std::fs::write(&p, &f).unwrap();
            let i = read(&p);
            assert_eq!((&*i.name, &*i.version, &*i.author, &*i.summary), ("good", "1.2-3", "Good Maker", "Does good"), "{ext}");
            std::fs::write(&p, &f[..f.len() / 2]).unwrap();
            read(&p);
        }
    }

    #[test]
    fn arch_linux() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(".PKGINFO"), "pkgname = good\npkgver = 2-1\npkgdesc = Does good\npackager = Unknown Packager\n").unwrap();
        let p = d.path().join("good-2-1-any.pkg.tar.zst");
        Command::new("tar").current_dir(d.path()).args(["--zstd", "-cf"]).arg(&p).arg(".PKGINFO").status().unwrap();
        let i = read(&p);
        assert_eq!((&*i.name, &*i.version, &*i.author), ("good", "2-1", ""));
    }

    #[test]
    fn red_hat() {
        let header = |tags: &[(u32, u32, &str)]| {
            let (mut index, mut data) = (vec![], vec![]);
            for (tag, kind, text) in tags {
                [*tag, *kind, data.len() as u32, 1].iter().for_each(|n| index.extend(n.to_be_bytes()));
                data.extend(text.bytes().chain([0]));
            }
            let mut h = vec![0x8e, 0xad, 0xe8, 1, 0, 0, 0, 0];
            h.extend((tags.len() as u32).to_be_bytes());
            h.extend((data.len() as u32).to_be_bytes());
            h.extend(index);
            h.extend(data);
            h
        };
        let mut f = vec![0xed, 0xab, 0xee, 0xdb];
        f.resize(96, 0);
        let first = header(&[(269, 6, "abcd")]);
        f.extend(&first);
        f.resize(96 + first.len().next_multiple_of(8), 0);
        f.extend(header(&[(1000, 6, "good"), (1001, 6, "3.1"), (1004, 9, "Does good"), (1015, 6, "Good Maker <a@b.c>")]));
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("good.rpm");
        std::fs::write(&p, &f).unwrap();
        let i = read(&p);
        assert_eq!((&*i.name, &*i.version, &*i.author, &*i.summary), ("good", "3.1", "Good Maker", "Does good"));
        for cut in (0..f.len()).step_by(3) {
            std::fs::write(&p, &f[..cut]).unwrap();
            read(&p);
        }
    }

    #[test]
    fn android_answers() {
        let look = |s: &str, i: &str| checked(format!(r#"{{"label":"A","author":"B","signature":"{s}","installed":{i}}}"#).as_bytes()).unwrap().signature;
        assert_eq!(look("intact", "null"), Signature::Intact);
        assert_eq!(look("intact", "\"same\""), Signature::AsInstalled);
        assert_eq!(look("intact", "\"other\""), Signature::NotAsInstalled);
        assert_eq!(look("damaged", "null"), Signature::Damaged);
        assert_eq!(look("unknown", "null"), Signature::NotChecked);
        assert_eq!(checked(b"not json"), None);
    }
}
