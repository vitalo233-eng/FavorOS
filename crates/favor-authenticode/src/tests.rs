//! The files are made by `tests/data/make.py`.

use super::*;
use std::io::Write;
use std::path::PathBuf;

const NOW: i64 = 1_798_243_200; // 26 December 2026

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn trust() -> Trust {
    Trust::from_certs(std::iter::once(CertificateDer::from(std::fs::read(data("root.der")).unwrap())))
}

fn look(path: &Path) -> Verdict {
    check(&File::open(path).unwrap(), &trust(), NOW, &mut |_| true).unwrap().verdict
}

fn signed(name: &str) -> Signed {
    match look(&data(name)) {
        Verdict::Signed(s) => s,
        v => panic!("{name}: {v:?}"),
    }
}

fn changed(name: &str, change: impl Fn(&mut Vec<u8>)) -> Verdict {
    let mut d = std::fs::read(data(name)).unwrap();
    change(&mut d);
    let p = std::env::temp_dir().join(format!("favor-authenticode-{}-{:?}", std::process::id(), std::thread::current().id()));
    File::create(&p).unwrap().write_all(&d).unwrap();
    let v = look(&p);
    std::fs::remove_file(&p).unwrap();
    v
}

#[test]
fn who_signed() {
    let s = signed("good.exe");
    assert_eq!((s.publisher.as_str(), s.problem, s.time), ("Добрый Издатель", None, None));
    assert_eq!(s.chain.len(), 2);
    assert_eq!(signed("ec.exe").problem, None);
    let s = signed("stamped.exe");
    assert_eq!((s.problem, s.time), (None, Some(1_590_969_600)));
    // The better one of two signatures counts.
    assert_eq!(signed("two.exe").problem, None);
}

#[test]
fn not_confirmed() {
    assert_eq!(signed("expired.exe").problem, Some(Why::Expired));
    assert_eq!(signed("alien.exe").problem, Some(Why::UnknownRoot));
    assert_eq!(signed("sha1.exe").problem, Some(Why::Weak));
    assert_eq!(signed("web.exe").problem, Some(Why::Other));
}

#[test]
fn without_a_signature() {
    assert!(matches!(look(&data("plain.exe")), Verdict::Unsigned));
    assert!(matches!(look(&data("plain.msi")), Verdict::Unsigned));
    assert!(matches!(look(&data("make.py")), Verdict::Unsigned));
}

#[test]
fn a_changed_program() {
    let broken = |v| matches!(v, Verdict::Broken);
    assert!(broken(changed("good.exe", |d| d[700] ^= 1)));
    assert!(broken(changed("good.exe", |d| d.extend(b"more"))));
    // The signature itself, the signature cut off.
    assert!(broken(changed("good.exe", |d| { let n = d.len(); d[n - 100] ^= 1 })));
    assert!(broken(changed("good.exe", |d| d.truncate(1100))));
    assert!(broken(look(&data("two-wrong.exe"))));
    // The checksum is not signed.
    assert!(!broken(changed("good.exe", |d| d[216] ^= 1)));
}

#[test]
fn installer_databases() {
    assert_eq!(signed("good.msi").problem, None);
    assert_eq!(signed("extended.msi").problem, None);
    assert!(matches!(look(&data("extended-wrong.msi")), Verdict::Broken));
    let at = |d: &[u8], what: &[u8]| d.windows(what.len()).position(|w| w == what).unwrap();
    assert!(matches!(changed("good.msi", |d| { let i = at(d, b"smallsmall"); d[i] = b'S' }), Verdict::Broken));
    assert!(matches!(changed("good.msi", |d| d[600] ^= 1), Verdict::Broken));
    // A name is signed only by the extended signature.
    let name = |d: &mut Vec<u8>| { let i = at(d, b"T\0a\0b\0l\0e\0"); d[i + 8] = b'f' };
    assert!(!matches!(changed("good.msi", name), Verdict::Broken));
    assert!(matches!(changed("extended.msi", name), Verdict::Broken));
}

#[test]
fn damaged_files_end_the_check() {
    for name in ["good.exe", "good.msi", "extended.msi", "stamped.exe"] {
        let len = std::fs::metadata(data(name)).unwrap().len() as usize;
        for i in (0..len).step_by(37) {
            changed(name, |d| d[i] = 0xff);
            changed(name, |d| d.truncate(i));
        }
    }
}

#[test]
fn revoked_certificates() {
    let t = trust();
    let ask = |name: &str, ca: &str| {
        signed(name).revocation(&t, NOW, &mut |url| std::fs::read(data(if url.ends_with("root.crl") { "root.crl" } else { ca })).ok())
    };
    assert_eq!(ask("good.exe", "ca.crl"), Revocation::Good);
    assert_eq!(ask("stamped.exe", "ca.crl"), Revocation::Good);
    assert_eq!(ask("revoked.exe", "ca.crl"), Revocation::Revoked);
    assert_eq!(ask("revoked.exe", "clean.crl"), Revocation::Good);
    assert_eq!(ask("revoked-later.exe", "ca.crl"), Revocation::Unknown);
    for list in ["none.crl", "stale.crl", "other.crl", "make.py"] {
        assert_eq!(ask("good.exe", list), Revocation::Unknown, "{list}");
    }
    assert_eq!(signed("good.exe").revocation(&t, NOW, &mut |_| None), Revocation::Unknown);
    assert_eq!(signed("alien.exe").revocation(&t, NOW, &mut |_| panic!("asks about an unknown certificate")), Revocation::Unknown);
}

#[test]
fn hash_and_stop() {
    let f = File::open(data("good.exe")).unwrap();
    let r = check(&f, &trust(), NOW, &mut |_| true).unwrap();
    let whole = digest::digest(&digest::SHA256, &std::fs::read(data("good.exe")).unwrap());
    assert_eq!(r.sha256, whole.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>());
    assert!(check(&f, &trust(), NOW, &mut |_| false).is_err());
}

/// `FAVOR_SIGNED=file:file cargo test -p favor-authenticode real_files -- --ignored --nocapture`
#[test]
#[ignore]
fn real_files() {
    let t = Trust::system();
    for p in std::env::var("FAVOR_SIGNED").unwrap().split(':') {
        let from = std::time::Instant::now();
        let v = check(&File::open(p).unwrap(), &t, NOW, &mut |_| true).unwrap().verdict;
        println!("{p}: {:?}", from.elapsed());
        match v {
            Verdict::Signed(s) => {
                let lists: Vec<_> = s.chain.iter().filter_map(|c| Cert::read(c)).flat_map(|c| c.lists()).collect();
                println!("  {:?} time {:?} problem {:?} chain {} {lists:?}", s.publisher, s.time, s.problem, s.chain.len());
                let r = s.revocation(&t, NOW, &mut |u| {
                    let o = std::process::Command::new("curl").args(["-sSfL", "--max-time", "20", "--", u]).output().ok()?;
                    println!("  {u}: {} bytes", o.stdout.len());
                    Some(o.stdout)
                });
                println!("  revocation {r:?}");
            }
            v => println!("  {v:?}"),
        }
    }
}
