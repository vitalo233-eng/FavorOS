//! Signatures of Windows programs (Authenticode) without the Windows layer: who signed an `.exe`
//! or `.msi`, whether the file is as it was signed, whether the certificate leads to a root this
//! system trusts and whether it was revoked.
//!
//! Here is only the reading of the formats. Digests and signatures are computed by ring, chains
//! and revocation lists are checked by webpki. What was not checked is never reported as good.

pub mod android;
mod container;
mod der;

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use ring::digest;
use ring::signature as alg;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, TrustAnchor, UnixTime};
use webpki::{CertRevocationList, EndEntityCert, KeyUsage};

use container::Container;
use der::{items, next, take, Item};

const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 7, 2];
const FILE_DIGEST: &[u8] = &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 2, 1, 4];
const MORE_SIGNATURES: &[u8] = &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 2, 4, 1];
const TIMESTAMP: &[u8] = &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 3, 3, 1];
const TIMESTAMP_INFO: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 16, 1, 4];
const CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 3];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 4];
const SIGNING_TIME: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 5];
const COUNTER_SIGNATURE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 6];
const RSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 10];
const RSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7];
const P384: &[u8] = &[0x2b, 0x81, 4, 0, 34];
const FOR_CODE: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 3];
const FOR_TIME: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 8];
/// A time stamp does not outlive the certificate.
const LIFETIME: &[u8] = &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 10, 3, 13];
const KEY_USES: &[u8] = &[0x55, 0x1d, 37];
const LISTS: &[u8] = &[0x55, 0x1d, 31];
const COMMON_NAME: &[u8] = &[0x55, 4, 3];
const ORGANIZATION: &[u8] = &[0x55, 4, 10];

/// Digests running side by side over the same data.
pub(crate) struct Hashes(Vec<(&'static digest::Algorithm, digest::Context)>);

impl Hashes {
    fn new(algs: &[&'static digest::Algorithm]) -> Self {
        Self(algs.iter().map(|a| (*a, digest::Context::new(a))).collect())
    }
    fn fresh(&self) -> Self {
        Self::new(&self.0.iter().map(|h| h.0).collect::<Vec<_>>())
    }
    fn update(&mut self, b: &[u8]) {
        self.0.iter_mut().for_each(|h| h.1.update(b));
    }
    fn finish(self) -> Vec<(&'static digest::Algorithm, digest::Digest)> {
        self.0.into_iter().map(|(a, c)| (a, c.finish())).collect()
    }
}

fn hash_of(oid: &[u8]) -> Option<&'static digest::Algorithm> {
    match oid {
        [0x2b, 14, 3, 2, 26] => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        [0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, n] => match n {
            1 => Some(&digest::SHA256),
            2 => Some(&digest::SHA384),
            3 => Some(&digest::SHA512),
            _ => None,
        },
        _ => None,
    }
}

/// Roots that signatures of programs may lead to.
pub struct Trust(Vec<TrustAnchor<'static>>);

impl Trust {
    pub fn from_certs<'a>(certs: impl Iterator<Item = CertificateDer<'a>>) -> Self {
        Self(certs.filter_map(|c| webpki::anchor_from_trusted_cert(&c).ok().map(|a| a.to_owned())).collect())
    }

    /// The list of the system and the two roots of Microsoft that the Windows layer trusts as well.
    pub fn system() -> Self {
        let own = [&include_bytes!("../roots/rootcertauthority2010.der")[..], include_bytes!("../roots/rootcertauthority2011.der")];
        let list = std::fs::read(Path::new("/etc/ssl/certs/ca-certificates.crt")).unwrap_or_default();
        Self::from_certs(CertificateDer::pem_slice_iter(&list).flatten().chain(own.into_iter().map(CertificateDer::from)))
    }
}

/// Why the publisher is not confirmed although the file is as it was signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The certificate was not valid at the time of the signature (now, without a time stamp).
    Expired,
    /// No root this system trusts.
    UnknownRoot,
    /// SHA-1 or a short key.
    Weak,
    /// Anything else, such as a certificate for another purpose.
    Other,
}

#[derive(Debug, Clone)]
pub struct Signed {
    /// As the certificate names it; say it only when [`Signed::problem`] is none.
    pub publisher: String,
    /// Time stamp of a third party, seconds since 1970.
    pub time: Option<i64>,
    pub problem: Option<Why>,
    chain: Vec<Vec<u8>>,
    others: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Unsigned,
    /// The file was changed after it was signed, or the signature itself is damaged.
    Broken,
    Signed(Signed),
}

pub struct Report {
    /// SHA-256 of the whole file.
    pub sha256: String,
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    Good,
    Revoked,
    /// No list, no network or a list out of date.
    Unknown,
}

fn set<'a>(attrs: &'a [u8], oid: &[u8]) -> Option<&'a [u8]> {
    items(attrs).find_map(|a| {
        let mut b = a.body;
        (take(&mut b, der::OID)?.body == oid).then_some(())?;
        Some(take(&mut b, der::SET)?.body)
    })
}

/// The parts of a certificate needed here.
struct Cert<'a> {
    serial: &'a [u8],
    issuer: Item<'a>,
    subject: Item<'a>,
    key: Item<'a>,
    extensions: &'a [u8],
}

impl<'a> Cert<'a> {
    fn read(der: &'a [u8]) -> Option<Self> {
        let mut all = der;
        let mut c = take(&mut all, der::SEQ)?.body;
        let mut t = take(&mut c, der::SEQ)?.body;
        take(&mut t, 0xa0);
        let serial = take(&mut t, der::INT)?.body;
        take(&mut t, der::SEQ)?;
        let issuer = take(&mut t, der::SEQ)?;
        take(&mut t, der::SEQ)?;
        let subject = take(&mut t, der::SEQ)?;
        let key = take(&mut t, der::SEQ)?;
        let extensions = items(t).find(|i| i.tag == 0xa3).and_then(|i| take(&mut { i.body }, der::SEQ)).map_or(&[][..], |i| i.body);
        Some(Self { serial, issuer, subject, key, extensions })
    }

    fn extension(&self, oid: &[u8]) -> Option<&'a [u8]> {
        items(self.extensions).find_map(|e| {
            let mut b = e.body;
            (take(&mut b, der::OID)?.body == oid).then_some(())?;
            items(b).find(|i| i.tag == der::OCTETS).map(|i| i.body)
        })
    }

    fn name(&self) -> String {
        let get = |oid: &[u8]| {
            items(self.subject.body).flat_map(|s| items(s.body)).find_map(|a| {
                let mut b = a.body;
                (take(&mut b, der::OID)?.body == oid).then_some(())?;
                let v = next(&mut b)?;
                let s = match v.tag {
                    // BMPString
                    0x1e => String::from_utf16_lossy(&v.body.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()),
                    0x14 => v.body.iter().map(|b| *b as char).collect(),
                    _ => String::from_utf8_lossy(v.body).into_owned(),
                };
                let s: String = s.chars().filter(|c| !hides(*c)).take(120).collect();
                Some(s.trim().to_string()).filter(|s| !s.is_empty())
            })
        };
        get(COMMON_NAME).or_else(|| get(ORGANIZATION)).unwrap_or_default()
    }

    /// Addresses of the lists of revoked certificates.
    fn lists(&self) -> Vec<String> {
        fn walk(d: &[u8], out: &mut Vec<String>) {
            for i in items(d) {
                match i.tag {
                    der::SEQ | 0xa0 => walk(i.body, out),
                    0x86 => out.extend(std::str::from_utf8(i.body).ok().filter(|u| u.starts_with("http://") || u.starts_with("https://")).map(String::from)),
                    _ => {}
                }
            }
        }
        let mut v = Vec::new();
        walk(self.extension(LISTS).unwrap_or_default(), &mut v);
        v
    }

    fn is_for(&self, usage: &[u8]) -> bool {
        self.extension(KEY_USES).and_then(|mut e| take(&mut e, der::SEQ)).is_some_and(|s| items(s.body).any(|o| o.body == usage))
    }
}

/// Characters that hide or reorder text.
fn hides(c: char) -> bool {
    c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

enum Check {
    Ok,
    Wrong,
    /// A kind of key that is not known here.
    Unknown,
}

/// Is `sig` the signature of `msg` by the key of `cert`? Old short keys and SHA-1 are taken
/// here, as this says only that the file is unchanged; [`Signed::problem`] tells about them.
fn signature_fits(cert: &Cert, hash: &'static digest::Algorithm, pss: bool, msg: &[u8], sig: &[u8]) -> Check {
    let parts = || {
        let mut k = cert.key.body;
        let mut a = take(&mut k, der::SEQ)?.body;
        Some((take(&mut a, der::OID)?.body, take(&mut a, der::OID).map(|o| o.body), take(&mut k, der::BITS)?.body.get(1..)?))
    };
    let Some((kind, curve, key)) = parts() else { return Check::Unknown };
    let id = hash.output_len();
    let how: &dyn alg::VerificationAlgorithm = match (kind == RSA_KEY, pss, id) {
        (true, false, 20) => &alg::RSA_PKCS1_1024_8192_SHA1_FOR_LEGACY_USE_ONLY,
        (true, false, 32) => &alg::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY,
        (true, false, 48) => &alg::RSA_PKCS1_2048_8192_SHA384,
        (true, false, 64) => &alg::RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY,
        (true, true, 32) => &alg::RSA_PSS_2048_8192_SHA256,
        (true, true, 48) => &alg::RSA_PSS_2048_8192_SHA384,
        (true, true, 64) => &alg::RSA_PSS_2048_8192_SHA512,
        (false, _, 32) if curve == Some(P256) => &alg::ECDSA_P256_SHA256_ASN1,
        (false, _, 48) if curve == Some(P256) => &alg::ECDSA_P256_SHA384_ASN1,
        (false, _, 32) if curve == Some(P384) => &alg::ECDSA_P384_SHA256_ASN1,
        (false, _, 48) if curve == Some(P384) => &alg::ECDSA_P384_SHA384_ASN1,
        _ => return Check::Unknown,
    };
    if alg::UnparsedPublicKey::new(how, key).verify(msg, sig).is_ok() { Check::Ok } else { Check::Wrong }
}

struct SignerInfo<'a> {
    issuer: Item<'a>,
    serial: &'a [u8],
    hash: &'static digest::Algorithm,
    /// Signed attributes with the tag they are signed with.
    signed: Vec<u8>,
    pss: bool,
    signature: &'a [u8],
    more: &'a [u8],
}

impl<'a> SignerInfo<'a> {
    fn read(i: Item<'a>) -> Option<Self> {
        let mut b = i.body;
        take(&mut b, der::INT)?;
        let mut id = take(&mut b, der::SEQ)?.body;
        let issuer = take(&mut id, der::SEQ)?;
        let serial = take(&mut id, der::INT)?.body;
        let hash = hash_of(take(&mut { take(&mut b, der::SEQ)?.body }, der::OID)?.body)?;
        let mut signed = take(&mut b, 0xa0)?.all.to_vec();
        signed[0] = der::SET;
        let pss = take(&mut { take(&mut b, der::SEQ)?.body }, der::OID)?.body == RSA_PSS;
        let signature = take(&mut b, der::OCTETS)?.body;
        Some(Self { issuer, serial, hash, signed, pss, signature, more: take(&mut b, 0xa1).map_or(&[][..], |i| i.body) })
    }

    fn attributes(&self) -> &[u8] {
        take(&mut &self.signed[..], der::SET).map_or(&[][..], |i| i.body)
    }

    /// Does this signature belong to `content` (of this type), made by one of `certs`?
    fn fits<'c>(&self, kind: Option<&[u8]>, content: &[u8], certs: &[&'c [u8]]) -> Result<&'c [u8], Check> {
        let a = self.attributes();
        let digest = set(a, MESSAGE_DIGEST).and_then(|mut s| take(&mut s, der::OCTETS)).ok_or(Check::Wrong)?;
        if digest.body != digest::digest(self.hash, content).as_ref() {
            return Err(Check::Wrong);
        }
        if let Some(kind) = kind {
            if set(a, CONTENT_TYPE).and_then(|mut s| take(&mut s, der::OID)).map(|o| o.body) != Some(kind) {
                return Err(Check::Wrong);
            }
        }
        let (der, cert) = certs
            .iter()
            .filter_map(|c| Some((*c, Cert::read(c)?)))
            .find(|(_, c)| c.serial == self.serial && c.issuer.body == self.issuer.body)
            .ok_or(Check::Unknown)?;
        match signature_fits(&cert, self.hash, self.pss, &self.signed, self.signature) {
            Check::Ok => Ok(der),
            c => Err(c),
        }
    }
}

struct SignedData<'a> {
    kind: &'a [u8],
    /// The signed value, with its tag.
    content: Item<'a>,
    certs: Vec<&'a [u8]>,
    signer: SignerInfo<'a>,
}

impl<'a> SignedData<'a> {
    /// A `ContentInfo` with one signature.
    fn read(i: Item<'a>) -> Option<Self> {
        let mut b = i.body;
        (take(&mut b, der::OID)?.body == SIGNED_DATA).then_some(())?;
        let mut b = take(&mut { take(&mut b, 0xa0)?.body }, der::SEQ)?.body;
        take(&mut b, der::INT)?;
        take(&mut b, der::SET)?;
        let mut c = take(&mut b, der::SEQ)?.body;
        let kind = take(&mut c, der::OID)?.body;
        let content = next(&mut { take(&mut c, 0xa0)?.body })?;
        let certs = take(&mut b, 0xa0).map(|c| items(c.body).filter(|i| i.tag == der::SEQ).map(|i| i.all).collect()).unwrap_or_default();
        take(&mut b, 0xa1);
        let mut signers = take(&mut b, der::SET)?.body;
        let signer = SignerInfo::read(next(&mut signers)?)?;
        signers.is_empty().then_some(Self { kind, content, certs, signer })
    }

    /// Algorithm and digest of the file.
    fn file_digest(&self) -> Option<(&'static digest::Algorithm, &'a [u8])> {
        let mut b = self.content.body;
        take(&mut b, der::SEQ)?;
        let mut d = take(&mut b, der::SEQ)?.body;
        let hash = hash_of(take(&mut { take(&mut d, der::SEQ)?.body }, der::OID)?.body)?;
        Some((hash, take(&mut d, der::OCTETS)?.body))
    }

    /// The other signatures of the file, which stand inside the first.
    fn more(&self) -> Vec<Option<SignedData<'a>>> {
        set(self.signer.more, MORE_SIGNATURES).map(|s| items(s).map(SignedData::read).collect()).unwrap_or_default()
    }

    /// Time by a third party whose certificate leads to a trusted root.
    fn time(&self, trust: &Trust) -> Option<i64> {
        let stamp = |token: Item| {
            let t = SignedData::read(token)?;
            (t.kind == TIMESTAMP_INFO && t.content.tag == der::OCTETS).then_some(())?;
            let cert = t.signer.fits(Some(TIMESTAMP_INFO), t.content.body, &t.certs).ok()?;
            let mut info = take(&mut { t.content.body }, der::SEQ)?.body;
            take(&mut info, der::INT)?;
            take(&mut info, der::OID)?;
            let mut print = take(&mut info, der::SEQ)?.body;
            let hash = hash_of(take(&mut { take(&mut print, der::SEQ)?.body }, der::OID)?.body)?;
            (take(&mut print, der::OCTETS)?.body == digest::digest(hash, self.signer.signature).as_ref()).then_some(())?;
            take(&mut info, der::INT)?;
            let at = der::time(take(&mut info, der::TIME)?)?;
            chain(cert, &t.certs, trust, at, FOR_TIME).ok()?;
            Some(at)
        };
        let old = |i: Item| {
            let s = SignerInfo::read(i)?;
            let cert = s.fits(None, self.signer.signature, &self.certs).ok()?;
            let at = der::time(next(&mut set(s.attributes(), SIGNING_TIME)?)?)?;
            chain(cert, &self.certs, trust, at, FOR_TIME).ok()?;
            Some(at)
        };
        let all = |oid| set(self.signer.more, oid).into_iter().flat_map(items);
        all(TIMESTAMP).find_map(stamp).or_else(|| all(COUNTER_SIGNATURE).find_map(old))
    }
}

fn at(t: i64) -> UnixTime {
    UnixTime::since_unix_epoch(std::time::Duration::from_secs(t.max(0) as u64))
}

/// The certificates from `cert` up to the one signed by a trusted root.
fn chain(cert: &[u8], certs: &[&[u8]], trust: &Trust, time: i64, usage: &'static [u8]) -> Result<Vec<Vec<u8>>, Why> {
    use webpki::Error as E;
    let der = CertificateDer::from(cert);
    let leaf = EndEntityCert::try_from(&der).map_err(|_| Why::Other)?;
    // Certificates in between may leave their purpose out, this one may not.
    if !Cert::read(cert).is_some_and(|c| c.is_for(usage)) {
        return Err(Why::Other);
    }
    let others: Vec<CertificateDer> = certs.iter().filter(|c| **c != cert).map(|c| CertificateDer::from(*c)).collect();
    match leaf.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, &trust.0, &others, at(time), KeyUsage::required_if_present(usage), None, None) {
        Ok(path) => {
            let mut v = vec![cert.to_vec()];
            v.extend(path.intermediate_certificates().map(|c| c.der().to_vec()));
            Ok(v)
        }
        Err(E::CertExpired { .. } | E::CertNotValidYet { .. }) => Err(Why::Expired),
        Err(E::UnknownIssuer) => Err(Why::UnknownRoot),
        Err(e) if format!("{e:?}").contains("Unsupported") || matches!(e, E::InvalidSignatureForPublicKey) => Err(Why::Weak),
        Err(_) => Err(Why::Other),
    }
}

/// Reads the whole file once, or twice for an installer database. `progress` gets the bytes read
/// and may stop the work by answering false.
pub fn check(file: &File, trust: &Trust, now: i64, progress: &mut dyn FnMut(u64) -> bool) -> io::Result<Report> {
    let size = file.metadata()?.len();
    let mut inside = container::open(file, size)?;
    let (raw, skip) = match &mut inside {
        Container::Pe(p) => (std::mem::take(&mut p.signature), p.skip.to_vec()),
        Container::Msi(m) => (std::mem::take(&mut m.signature), vec![]),
        _ => (vec![], vec![]),
    };
    let signature = next(&mut &raw[..]).and_then(SignedData::read);
    let all: Option<Vec<SignedData>> = signature.map(|s| {
        let more = s.more();
        std::iter::once(Some(s)).chain(more).collect::<Option<Vec<_>>>()
    }).unwrap_or(None);
    let digests: Option<Vec<_>> = all.as_ref().and_then(|a| a.iter().map(SignedData::file_digest).collect());
    let mut algs: Vec<&'static digest::Algorithm> = Vec::new();
    for (a, _) in digests.iter().flatten() {
        if !algs.contains(a) {
            algs.push(a);
        }
    }

    let (mut whole, mut parts) = (digest::Context::new(&digest::SHA256), Hashes::new(&algs));
    let mut buf = vec![0; 1 << 20];
    let mut done = 0;
    while done < size {
        // Up to the next place that is left out, or through it.
        let gap = skip.iter().find(|s| done < s.1);
        let (end, signed) = match gap {
            Some(s) if done >= s.0 => (s.1, false),
            Some(s) => (s.0, true),
            None => (size, true),
        };
        let n = (end - done).min(buf.len() as u64) as usize;
        file.read_exact_at(&mut buf[..n], done)?;
        whole.update(&buf[..n]);
        if signed && matches!(inside, Container::Pe(_)) {
            parts.update(&buf[..n]);
        }
        done += n as u64;
        if !progress(done) {
            return Err(io::ErrorKind::Interrupted.into());
        }
    }
    let sha256 = whole.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let verdict = match &inside {
        Container::Plain => Verdict::Unsigned,
        Container::Damaged => Verdict::Broken,
        Container::Msi(m) if m.digest(file, &mut parts).is_err() => Verdict::Broken,
        Container::Pe(_) | Container::Msi(_) => {
            let have = parts.finish();
            match (all, digests) {
                (Some(all), Some(digests)) if digests.iter().all(|(a, d)| have.iter().any(|h| h.0 == *a && h.1.as_ref() == *d)) => judge(&all, trust, now),
                _ => Verdict::Broken,
            }
        }
    };
    Ok(Report { sha256, verdict })
}

/// The digest of the file fits every signature; the best confirmed one speaks for the file.
fn judge(all: &[SignedData], trust: &Trust, now: i64) -> Verdict {
    let mut best: Option<Signed> = None;
    for s in all {
        let cert = match s.signer.fits(Some(FILE_DIGEST), s.content.body, &s.certs) {
            _ if s.kind != FILE_DIGEST => return Verdict::Broken,
            Ok(c) => c,
            Err(Check::Unknown) => {
                best.get_or_insert(Signed { publisher: String::new(), time: None, problem: Some(Why::Other), chain: vec![], others: vec![] });
                continue;
            }
            Err(_) => return Verdict::Broken,
        };
        let Some(c) = Cert::read(cert) else { return Verdict::Broken };
        let time = s.time(trust);
        let weak = s.signer.hash.output_len() == 20 || s.file_digest().is_none_or(|d| d.0.output_len() == 20);
        let found = chain(cert, &s.certs, trust, time.filter(|_| !c.is_for(LIFETIME)).unwrap_or(now), FOR_CODE);
        let (chain, problem) = match found {
            Ok(v) => (v, weak.then_some(Why::Weak)),
            Err(w) => (vec![], Some(if weak { Why::Weak } else { w })),
        };
        let one = Signed { publisher: c.name(), time, problem, chain, others: s.certs.iter().map(|c| c.to_vec()).collect() };
        if best.as_ref().is_none_or(|b| b.problem.is_some() && one.problem.is_none()) {
            best = Some(one);
        }
    }
    best.map_or(Verdict::Broken, Verdict::Signed)
}

/// Until when a list of revoked certificates is good; `None` when it is none.
pub fn list_good_until(crl: &[u8]) -> Option<i64> {
    let mut c = take(&mut { crl }, der::SEQ)?.body;
    let mut t = take(&mut c, der::SEQ)?.body;
    take(&mut t, der::INT);
    take(&mut t, der::SEQ)?;
    take(&mut t, der::SEQ)?;
    next(&mut t)?;
    der::time(next(&mut t)?)
}

impl Signed {
    /// Asks the lists of revoked certificates of everyone in the chain. `fetch` brings a list by
    /// its address; its signature and age are checked here. A signature made before the
    /// certificate was revoked, with a time stamp, is not taken for a revoked one.
    pub fn revocation(&self, trust: &Trust, now: i64, fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>) -> Revocation {
        if self.problem.is_some() || self.chain.is_empty() {
            return Revocation::Unknown;
        }
        let certs: Vec<Cert> = self.chain.iter().filter_map(|c| Cert::read(c)).collect();
        let mut lists: Vec<CertRevocationList> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for c in &certs {
            for url in c.lists() {
                if seen.contains(&url) {
                    break;
                }
                let got = fetch(&url).filter(|l| list_good_until(l).is_some_and(|t| t > now));
                if let Some(l) = got.and_then(|l| webpki::OwnedCertRevocationList::from_der(&l).ok()) {
                    lists.push(l.into());
                    seen.push(url);
                    break;
                }
            }
        }
        let refs: Vec<&CertRevocationList> = lists.iter().collect();
        let Ok(options) = webpki::RevocationOptionsBuilder::new(&refs) else { return Revocation::Unknown };
        let der = CertificateDer::from(&self.chain[0][..]);
        let Ok(leaf) = EndEntityCert::try_from(&der) else { return Revocation::Unknown };
        let others: Vec<CertificateDer> = self.others.iter().filter(|c| **c != self.chain[0]).map(|c| CertificateDer::from(&c[..])).collect();
        // The signature of every list is checked on the way.
        let time = at(self.time.filter(|_| !certs[0].is_for(LIFETIME)).unwrap_or(now));
        match leaf.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, &trust.0, &others, time, KeyUsage::required_if_present(FOR_CODE), Some(options.build()), None) {
            Ok(_) => Revocation::Good,
            Err(webpki::Error::CertRevoked) => {
                let since = certs.iter().filter_map(|c| {
                    lists.iter().filter(|l| l.issuer() == c.issuer.body).find_map(|l| Some(l.find_serial(c.serial).ok()??.revocation_date.as_secs() as i64))
                });
                match (self.time, since.min()) {
                    // The check ends at the first revoked certificate: nothing is said of the rest.
                    (Some(signed), Some(since)) if signed < since => Revocation::Unknown,
                    _ => Revocation::Revoked,
                }
            }
            Err(_) => Revocation::Unknown,
        }
    }
}

#[cfg(test)]
mod tests;
