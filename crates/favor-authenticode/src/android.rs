//! Signatures of Android packages: schemes v2 and v3 (a block before the central directory of the
//! ZIP) and the old one of JAR files (`META-INF/*.SF`). Certificates of Android are self-signed:
//! they name nobody for sure, but tell whether two packages were made by the same hands.

use ring::digest;

use crate::der::{self, items, next, take};
use crate::{hash_of, set, signature_fits, Cert, Check, MESSAGE_DIGEST, RSA_PSS, SIGNED_DATA};

const V2: u32 = 0x7109_871a;
const V3: u32 = 0xf053_68c0;
const V31: u32 = 0x1b93_ad61;
/// The attribute of v3 with the certificates that were used before this one.
const LINEAGE: u32 = 0x3ba0_6f8c;
/// In v2: a newer scheme was used too, so its absence means that somebody took it away.
const NEWER: u32 = 0xbeef_f00d;
const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Unsigned,
    /// Changed after it was signed, or the signature is not made as it must be.
    Broken,
    /// Signed in a way that is not known here: nothing is claimed.
    Unknown,
    Signed(Signer),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    /// As written in the certificate; nobody checked it.
    pub name: String,
    /// SHA-256 of the certificate.
    pub cert: String,
    /// The same of the certificates it replaced.
    pub before: Vec<String>,
}

impl Signer {
    fn of(cert: &[u8], before: Vec<String>) -> Option<Self> {
        Some(Self { name: Cert::read(cert)?.name(), cert: sum(cert), before })
    }

    /// Android takes this package as an update of one signed by `installed`.
    pub fn may_update(&self, installed: &Signer) -> bool {
        self.cert == installed.cert || self.before.contains(&installed.cert) || installed.before.contains(&self.cert)
    }
}

fn sum(d: &[u8]) -> String {
    digest::digest(&digest::SHA256, d).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Entries of the archive, unpacked.
pub trait Files {
    fn names(&self) -> Vec<String>;
    fn read(&self, name: &str) -> Option<Vec<u8>>;
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn number(d: &mut &[u8]) -> Option<u32> {
    let v = u32_at(d, 0)?;
    *d = &d[4..];
    Some(v)
}

/// A value with its length before it.
fn part<'a>(d: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = u32_at(d, 0)? as usize;
    let v = d.get(4..4usize.checked_add(n)?)?;
    *d = &d[4 + n..];
    Some(v)
}

/// All such values, `None` when something is left over.
fn parts(mut d: &[u8]) -> Option<Vec<&[u8]>> {
    let mut v = Vec::new();
    while !d.is_empty() {
        v.push(part(&mut d)?);
    }
    Some(v)
}

struct Zip {
    /// Start of the signing block, or of the central directory when there is none.
    contents: usize,
    directory: usize,
    end: usize,
}

/// The block with the signatures as `(id, value)`.
fn open(data: &[u8]) -> Option<(Zip, Vec<(u32, &[u8])>)> {
    let from = data.len().checked_sub(22)?;
    let end = (from.saturating_sub(65_535)..=from).rev().find(|i| {
        data[*i..].starts_with(b"PK\x05\x06") && u16::from_le_bytes([data[*i + 20], data[*i + 21]]) as usize == data.len() - i - 22
    })?;
    let directory = u32_at(data, end + 16)? as usize;
    if directory > end {
        return None;
    }
    let mut zip = Zip { contents: directory, directory, end };
    let mut found = Vec::new();
    if directory >= 32 && &data[directory - 16..directory] == b"APK Sig Block 42" {
        let size = u64::from_le_bytes(data[directory - 24..directory - 16].try_into().ok()?);
        let start = directory.checked_sub(usize::try_from(size).ok()?.checked_add(8)?)?;
        if data.get(start..start + 8)? != size.to_le_bytes() {
            return None;
        }
        let mut b = data.get(start + 8..directory - 24)?;
        while !b.is_empty() {
            let n = usize::try_from(u64::from_le_bytes(b.get(..8)?.try_into().ok()?)).ok()?;
            let v = b.get(8..8usize.checked_add(n)?)?;
            found.push((u32_at(v, 0)?, v.get(4..)?));
            b = &b[8 + n..];
        }
        zip.contents = start;
    }
    Some((zip, found))
}

/// Digest of the package in pieces of one megabyte, without the signing block.
fn content(data: &[u8], zip: &Zip, hash: &'static digest::Algorithm) -> Vec<u8> {
    let mut end = data[zip.end..].to_vec();
    end[16..20].copy_from_slice(&(zip.contents as u32).to_le_bytes());
    let pieces: Vec<&[u8]> = [&data[..zip.contents], &data[zip.directory..zip.end], &end[..]].into_iter().flat_map(|s| s.chunks(CHUNK)).collect();
    let mut all = digest::Context::new(hash);
    all.update(&[0x5a]);
    all.update(&(pieces.len() as u32).to_le_bytes());
    // In pieces so that all processors help.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let each = pieces.len().div_ceil(threads).max(1);
    let sums: Vec<Vec<u8>> = std::thread::scope(|s| {
        let work: Vec<_> = pieces
            .chunks(each)
            .map(|some| {
                s.spawn(move || {
                    let mut v = Vec::new();
                    for p in some {
                        let mut c = digest::Context::new(hash);
                        c.update(&[0xa5]);
                        c.update(&(p.len() as u32).to_le_bytes());
                        c.update(p);
                        v.extend_from_slice(c.finish().as_ref());
                    }
                    v
                })
            })
            .collect();
        work.into_iter().map(|w| w.join().unwrap_or_default()).collect()
    });
    sums.iter().for_each(|s| all.update(s));
    all.finish().as_ref().to_vec()
}

/// Digest and padding of a signature algorithm known here.
fn algorithm(id: u32) -> Option<(&'static digest::Algorithm, bool)> {
    Some(match id {
        0x0101 => (&digest::SHA256, true),
        0x0102 => (&digest::SHA512, true),
        0x0103 | 0x0201 => (&digest::SHA256, false),
        0x0104 | 0x0202 => (&digest::SHA512, false),
        _ => return None,
    })
}

fn block(data: &[u8], zip: &Zip, value: &[u8], v3: bool) -> Verdict {
    let mut v = value;
    let Some(signers) = part(&mut v).filter(|_| v.is_empty()).and_then(parts).filter(|s| !s.is_empty()) else { return Verdict::Broken };
    let mut first = None;
    for s in signers {
        match signer(data, zip, s, v3) {
            None => return Verdict::Broken,
            Some(Verdict::Signed(s)) => first = first.or(Some(s)),
            Some(other) => return other,
        }
    }
    first.map_or(Verdict::Broken, Verdict::Signed)
}

/// `None`: not made as it must be.
fn signer(data: &[u8], zip: &Zip, mut s: &[u8], v3: bool) -> Option<Verdict> {
    let signed = part(&mut s)?;
    let versions = if v3 { Some((number(&mut s)?, number(&mut s)?)) } else { None };
    let signatures = parts(part(&mut s)?)?;
    let key = part(&mut s)?;

    let mut b = signed;
    let digests = parts(part(&mut b)?)?;
    let certs = parts(part(&mut b)?)?;
    if v3 && Some((number(&mut b)?, number(&mut b)?)) != versions {
        return None;
    }
    let more = parts(part(&mut b)?)?;
    if !v3 && more.iter().any(|a| u32_at(a, 0) == Some(NEWER)) {
        return None;
    }
    let cert = *certs.first()?;
    let read = Cert::read(cert)?;
    // The key beside the signature is the one of the certificate.
    if read.key.all != key {
        return None;
    }

    let mut good = None;
    for mut one in signatures {
        let (id, sig) = (number(&mut one)?, part(&mut one)?);
        let Some((hash, pss)) = algorithm(id) else { continue };
        match signature_fits(&read, hash, pss, signed, sig) {
            Check::Ok => {}
            Check::Wrong => return None,
            Check::Unknown => continue,
        }
        let digest = digests.iter().find_map(|d| {
            let mut d = *d;
            (number(&mut d)? == id).then(|| part(&mut d)).flatten()
        })?;
        good = Some((hash, digest));
    }
    let Some((hash, digest)) = good else { return Some(Verdict::Unknown) };
    if content(data, zip, hash) != digest {
        return None;
    }
    let before = more.iter().find_map(|a| {
        let mut a = *a;
        (number(&mut a)? == LINEAGE).then(|| lineage(a)).flatten()
    });
    Some(Verdict::Signed(Signer::of(cert, before.unwrap_or_default().into_iter().filter(|c| *c != sum(cert)).collect())?))
}

fn lineage(mut a: &[u8]) -> Option<Vec<String>> {
    number(&mut a)?;
    parts(a)?.into_iter().map(|mut node| Some(sum(part(&mut part(&mut node)?)?))).collect()
}

/// Who signed the package, and is it as it was signed?
pub fn check(data: &[u8], files: &dyn Files) -> Verdict {
    let Some((zip, blocks)) = open(data) else { return Verdict::Broken };
    let get = |id| blocks.iter().find(|b| b.0 == id).map(|b| b.1);
    if let Some(v) = get(V31).or_else(|| get(V3)) {
        return block(data, &zip, v, true);
    }
    if let Some(v) = get(V2) {
        return block(data, &zip, v, false);
    }
    jar(files)
}

/// The certificate only, for a package that Android itself has checked and installed.
pub fn signer_of(data: &[u8], files: &dyn Files) -> Option<Signer> {
    let (_, blocks) = open(data)?;
    for (id, v3) in [(V31, true), (V3, true), (V2, false)] {
        let Some((_, mut v)) = blocks.iter().find(|b| b.0 == id) else { continue };
        let mut s = *parts(part(&mut v)?)?.first()?;
        let mut signed = part(&mut s)?;
        part(&mut signed)?;
        let cert = *parts(part(&mut signed)?)?.first()?;
        if v3 {
            number(&mut signed)?;
            number(&mut signed)?;
        }
        let before = parts(part(&mut signed)?)?.iter().find_map(|a| {
            let mut a = *a;
            (number(&mut a)? == LINEAGE).then(|| lineage(a)).flatten()
        });
        return Signer::of(cert, before.unwrap_or_default().into_iter().filter(|c| *c != sum(cert)).collect());
    }
    match jar(files) {
        Verdict::Signed(s) => Some(s),
        _ => None,
    }
}

// ───────────────────────────── The old signature of JAR files ─────────────────────────────

/// Sections of a manifest: attributes with their names in lower case, and the bytes of each.
fn sections(text: &[u8]) -> Vec<(Vec<(String, String)>, &[u8])> {
    let mut out = Vec::new();
    let (mut start, mut at) = (0, 0);
    let mut lines: Vec<Vec<u8>> = Vec::new();
    let mut close = |lines: &mut Vec<Vec<u8>>, raw| {
        if !lines.is_empty() {
            let attrs = lines
                .drain(..)
                .filter_map(|l| String::from_utf8_lossy(&l).split_once(':').map(|(k, v)| (k.trim().to_lowercase(), v.strip_prefix(' ').unwrap_or(v).to_string())))
                .collect();
            out.push((attrs, raw));
        }
    };
    while at < text.len() {
        let end = text[at..].iter().position(|b| *b == b'\n').map_or(text.len(), |n| at + n + 1);
        let line = &text[at..end];
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        at = end;
        if line.is_empty() {
            close(&mut lines, &text[start..at]);
            start = at;
        } else if let (Some(rest), Some(last)) = (line.strip_prefix(b" "), lines.last_mut()) {
            last.extend_from_slice(rest);
        } else {
            lines.push(line.to_vec());
        }
    }
    close(&mut lines, &text[start..]);
    out
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut bits, mut n) = (Vec::new(), 0u32, 0);
    for c in s.trim().trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// Does the strongest digest called `<name>-Digest<suffix>` belong to `data`? `None`: there is none.
fn digest_fits(attrs: &[(String, String)], suffix: &str, data: &[u8]) -> Option<bool> {
    let all: [(&str, &'static digest::Algorithm); 4] =
        [("sha-512", &digest::SHA512), ("sha-384", &digest::SHA384), ("sha-256", &digest::SHA256), ("sha1", &digest::SHA1_FOR_LEGACY_USE_ONLY)];
    let find = |name: String| attrs.iter().find(|a| a.0 == name).map(|a| &a.1);
    all.iter().find_map(|(name, hash)| {
        let want = find(format!("{name}-digest{suffix}")).or_else(|| find(format!("{}-digest{suffix}", name.replace("sha1", "sha-1"))))?;
        Some(base64(want).is_some_and(|w| w == digest::digest(hash, data).as_ref()))
    })
}

/// The certificate whose key signed `text`, by a PKCS #7 that lies beside it.
fn detached<'a>(p7: &'a [u8], text: &[u8]) -> Result<&'a [u8], Check> {
    let read = || {
        let mut b = take(&mut { p7 }, der::SEQ)?.body;
        (take(&mut b, der::OID)?.body == SIGNED_DATA).then_some(())?;
        let mut b = take(&mut { take(&mut b, 0xa0)?.body }, der::SEQ)?.body;
        take(&mut b, der::INT)?;
        take(&mut b, der::SET)?;
        take(&mut b, der::SEQ)?;
        let certs: Vec<&[u8]> = take(&mut b, 0xa0)?.body.pipe(|c| items(c).filter(|i| i.tag == der::SEQ).map(|i| i.all).collect());
        take(&mut b, 0xa1);
        let mut s = next(&mut { take(&mut b, der::SET)?.body })?.body;
        take(&mut s, der::INT)?;
        let mut id = take(&mut s, der::SEQ)?.body;
        let (issuer, serial) = (take(&mut id, der::SEQ)?, take(&mut id, der::INT)?.body);
        let hash = hash_of(take(&mut { take(&mut s, der::SEQ)?.body }, der::OID)?.body)?;
        let signed = take(&mut s, 0xa0);
        let pss = take(&mut { take(&mut s, der::SEQ)?.body }, der::OID)?.body == RSA_PSS;
        let sig = take(&mut s, der::OCTETS)?.body;
        let der = *certs.iter().find(|c| Cert::read(c).is_some_and(|c| c.serial == serial && c.issuer.body == issuer.body))?;
        Some((der, hash, signed, pss, sig))
    };
    let (der, hash, signed, pss, sig) = read().ok_or(Check::Unknown)?;
    let cert = Cert::read(der).ok_or(Check::Unknown)?;
    let message = match signed {
        None => text.to_vec(),
        Some(a) => {
            let d = set(a.body, MESSAGE_DIGEST).and_then(|mut s| take(&mut s, der::OCTETS)).ok_or(Check::Wrong)?;
            if d.body != digest::digest(hash, text).as_ref() {
                return Err(Check::Wrong);
            }
            let mut all = a.all.to_vec();
            all[0] = der::SET;
            all
        }
    };
    match signature_fits(&cert, hash, pss, &message, sig) {
        Check::Ok => Ok(der),
        c => Err(c),
    }
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

fn jar(files: &dyn Files) -> Verdict {
    let names = files.names();
    let upper = |n: &String| n.to_uppercase();
    let in_meta = |n: &str| n.starts_with("META-INF/") && !n["META-INF/".len()..].contains('/');
    let block = names.iter().find(|n| in_meta(&upper(n)) && [".RSA", ".EC", ".DSA"].iter().any(|e| upper(n).ends_with(e)));
    let Some(block) = block else { return Verdict::Unsigned };
    let text = format!("{}.SF", &block[..block.rfind('.').unwrap_or(0)]);
    let (Some(p7), Some(sf), Some(manifest)) = (files.read(block), files.read(&text), files.read("META-INF/MANIFEST.MF")) else { return Verdict::Broken };
    let cert = match detached(&p7, &sf) {
        Ok(c) => c,
        Err(Check::Wrong) => return Verdict::Broken,
        Err(_) => return Verdict::Unknown,
    };
    let of_sf = sections(&sf);
    let Some((head, _)) = of_sf.first() else { return Verdict::Broken };
    // Signed by a newer scheme too, and that block is gone: somebody took it away.
    if head.iter().any(|a| a.0 == "x-android-apk-signed" && !a.1.trim().is_empty()) {
        return Verdict::Broken;
    }
    let of_manifest = sections(&manifest);
    let name = |s: &(Vec<(String, String)>, &[u8])| s.0.iter().find(|a| a.0 == "name").map(|a| a.1.clone());
    if digest_fits(head, "-manifest", &manifest) != Some(true) {
        // Then every section on its own.
        for m in of_manifest.iter().skip(1) {
            let n = name(m);
            if !of_sf.iter().skip(1).any(|s| name(s) == n && digest_fits(&s.0, "", m.1) == Some(true)) {
                return Verdict::Broken;
            }
        }
    }
    for n in &names {
        let up = upper(n);
        let of_signature = in_meta(&up) && (up.ends_with("/MANIFEST.MF") || [".SF", ".RSA", ".EC", ".DSA"].iter().any(|e| up.ends_with(e)));
        if n.ends_with('/') || of_signature {
            continue;
        }
        let listed = of_manifest.iter().skip(1).find(|m| name(m).as_ref() == Some(n));
        let fits = listed.zip(files.read(n)).and_then(|(m, data)| digest_fits(&m.0, "", &data));
        if fits != Some(true) {
            return Verdict::Broken;
        }
    }
    // The same name twice: Android and this check could read different ones.
    let mut sorted = names.clone();
    sorted.sort();
    if sorted.windows(2).any(|w| w[0] == w[1]) {
        return Verdict::Broken;
    }
    Signer::of(cert, vec![]).map_or(Verdict::Broken, Verdict::Signed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    /// Stored entries only, which is all the samples have.
    struct Stored(Vec<(String, Vec<u8>)>);
    impl Files for Stored {
        fn names(&self) -> Vec<String> {
            self.0.iter().map(|e| e.0.clone()).collect()
        }
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.iter().find(|e| e.0 == name).map(|e| e.1.clone())
        }
    }

    fn unzip(d: &[u8]) -> Stored {
        let Some((zip, _)) = open(d) else { return Stored(vec![]) };
        let (mut at, mut v) = (zip.directory, vec![]);
        while d.get(at..at + 4) == Some(b"PK\x01\x02") {
            let u16_at = |i: usize| d.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
            let u32_at = |i: usize| u32_at(d, i).unwrap_or(0) as usize;
            let (size, name, local) = (u32_at(at + 20), u16_at(at + 28), u32_at(at + 42));
            let from = local + 30 + u16_at(local + 26) + u16_at(local + 28);
            let name_bytes = d.get(at + 46..at + 46 + name).unwrap_or_default();
            v.push((String::from_utf8_lossy(name_bytes).into_owned(), d.get(from..from + size).unwrap_or_default().to_vec()));
            at += 46 + name + u16_at(at + 30) + u16_at(at + 32);
        }
        Stored(v)
    }

    fn sample(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
    }

    fn look(d: &[u8]) -> Verdict {
        check(d, &unzip(d))
    }

    fn signed(name: &str) -> Signer {
        match look(&sample(name)) {
            Verdict::Signed(s) => s,
            v => panic!("{name}: {v:?}"),
        }
    }

    #[test]
    fn all_schemes() {
        for n in ["v1.apk", "v1-attrs.apk", "v2.apk", "v2-ec.apk", "v3.apk"] {
            let s = signed(n);
            assert_eq!((s.name.as_str(), s.cert.len()), (if n == "v2-ec.apk" { "Other Maker" } else { "Good Maker" }, 64), "{n}");
            assert_eq!(signer_of(&sample(n), &unzip(&sample(n))).map(|s| s.cert), Some(s.cert), "{n}");
        }
        assert_eq!(look(&sample("plain.apk")), Verdict::Unsigned);
    }

    #[test]
    fn same_hands() {
        let (one, two, other) = (signed("v1.apk"), signed("v2.apk"), signed("v2-ec.apk"));
        assert!(two.may_update(&one) && !other.may_update(&one));
        // A new key with the proof that the old one gave it the place.
        let moved = signed("v3-moved.apk");
        assert!(moved.may_update(&one) && moved.cert != one.cert);
    }

    #[test]
    fn a_changed_package() {
        for n in ["v1.apk", "v1-attrs.apk", "v2.apk", "v2-ec.apk", "v3.apk"] {
            let d = sample(n);
            let at = d.windows(12).position(|w| w == b"hello, world").unwrap();
            let mut bad = d.clone();
            bad[at] ^= 1;
            assert_eq!(look(&bad), Verdict::Broken, "{n}");
        }
        // The newer signature taken away, and a file added to an old package.
        assert_eq!(look(&sample("v1-stripped.apk")), Verdict::Broken);
        assert_eq!(look(&sample("v2-stripped.apk")), Verdict::Broken);
        assert_eq!(look(&sample("v1-added.apk")), Verdict::Broken);
        assert_eq!(look(&sample("v2-otherkey.apk")), Verdict::Broken);
    }

    #[test]
    fn damaged_packages_end_the_check() {
        for n in ["v1.apk", "v2.apk", "v3-moved.apk"] {
            let d = sample(n);
            for cut in (0..d.len()).step_by(7) {
                look(&d[..cut]);
            }
            let mut seed = 1u32;
            for _ in 0..3000 {
                let mut bad = d.clone();
                for _ in 0..3 {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let at = seed as usize % bad.len();
                    bad[at] = (seed >> 24) as u8;
                }
                look(&bad);
            }
        }
    }

    /// Real packages: `FAVOR_APKS=<folder> cargo test … -- --ignored real_packages --nocapture`.
    #[test]
    #[ignore]
    fn real_packages() {
        let mut all: BTreeMap<PathBuf, Verdict> = BTreeMap::new();
        for e in std::fs::read_dir(std::env::var("FAVOR_APKS").unwrap()).unwrap().flatten() {
            let d = std::fs::read(e.path()).unwrap();
            let t = std::time::Instant::now();
            // Only the block: entries of real packages are compressed.
            let v = check(&d, &Stored(vec![]));
            println!("{} {} MB {:?}: {v:?}", e.path().display(), d.len() >> 20, t.elapsed());
            all.insert(e.path(), v);
        }
    }
}
