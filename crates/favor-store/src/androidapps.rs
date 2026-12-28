//! Android programs from F-Droid. The catalogue comes straight from f-droid.org: `entry.jar` is
//! signed with the key of the repository and names the checksum of the index, the index names the
//! checksum of every package and icon. `favor-droid install` puts a package into Android.

use serde::de::{DeserializeOwned, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const REPO: &str = "https://f-droid.org/repo";
/// F-Droid's own list of mirrors, the quick ones. Nothing is believed because of where it came
/// from: every file is checked against the catalogue F-Droid signed.
const MIRRORS: &[&str] = &["https://mirror.cyberbits.eu/fdroid/repo", "https://ftp.fau.de/fdroid/repo"];
/// Slower than this (bytes a second), another server is tried.
const SLOW: u32 = 400_000;
/// SHA-256 of the certificate F-Droid signs its repository with (f-droid.org/docs/Release_Channels_and_Signing_Keys).
const REPO_CERT: &str = "43238d512c1e5eb2d6569f4a3afbf5523418b82e0a3ed1552770abb9a9c9ccab";
/// Android 17.
const API_LEVEL: u32 = 37;
/// The index has 79 MB now; an endless answer must not fill the drive.
const MAX_INDEX: u64 = 400 << 20;
const MAX_ICON: u64 = 2 << 20;
const PREFIX: &str = "android:";
/// Raise it when `App` changes: a catalogue kept by another version is fetched again.
const CACHE_FORMAT: u32 = 1;

pub fn is_android(id: &str) -> bool {
    id.starts_with(PREFIX)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub package: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub developer: String,
    pub license: String,
    pub version: String,
    pub code: u64,
    /// `/org.example_12.apk` in the repository.
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub icon: String,
    pub icon_sha256: String,
    pub categories: Vec<String>,
    pub updated: u64,
    /// What F-Droid warns about: advertising, tracking, services that are not free.
    pub warnings: Vec<String>,
}

impl App {
    pub fn id(&self) -> String {
        format!("{PREFIX}{}", self.package)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Catalogue {
    format: u32,
    lang: String,
    arch: String,
    timestamp: u64,
    pub apps: Vec<App>,
}

/// What Android has now.
#[derive(Clone, Default)]
pub struct Installed {
    /// Android itself is on the drive.
    pub android: bool,
    pub apps: HashMap<String, Version>,
}

#[derive(Clone, Default, PartialEq)]
pub struct Version {
    pub name: String,
    /// 0: not known.
    pub code: u64,
}

impl Installed {
    pub fn updatable(&self, app: &App) -> bool {
        self.apps.get(&app.package).is_some_and(|v| v.code > 0 && v.code < app.code)
    }
}

// ---- the index --------------------------------------------------------------------------------

thread_local! {
    static LANG: RefCell<String> = RefCell::new("en".into());
}

/// How well a text in `tag` suits a person who reads `lang`; less is better.
fn rank(tag: &str, lang: &str) -> u8 {
    let (tag, lang) = (tag.replace('_', "-").to_ascii_lowercase(), lang.replace('_', "-").to_ascii_lowercase());
    let short = |s: &str| s.split('-').next().unwrap_or("").to_string();
    if tag == lang {
        0
    } else if short(&tag) == short(&lang) {
        1
    } else if tag == "en-us" {
        2
    } else if short(&tag) == "en" {
        3
    } else {
        4
    }
}

/// `{"en-US": …, "uk": …}`: only the value that suits the reader is kept.
struct Best<T>(Option<T>);

impl<T> Default for Best<T> {
    fn default() -> Self {
        Best(None)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Best<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: DeserializeOwned> Visitor<'de> for V<T> {
            type Value = Best<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("values by language")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Best<T>, A::Error> {
                let lang = LANG.with(|l| l.borrow().clone());
                let mut best: Option<(u8, T)> = None;
                while let Some(tag) = map.next_key::<String>()? {
                    let r = rank(&tag, &lang);
                    if best.as_ref().is_none_or(|(b, _)| r < *b) {
                        best = Some((r, map.next_value()?));
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Best(best.map(|(_, v)| v)))
            }
        }
        d.deserialize_map(V(PhantomData))
    }
}

#[derive(Deserialize)]
struct Entry {
    timestamp: u64,
    index: IndexFile,
}

#[derive(Deserialize)]
struct IndexFile {
    name: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Index {
    #[serde(default)]
    repo: Repo,
    packages: HashMap<String, Package>,
}

#[derive(Default, Deserialize)]
struct Repo {
    #[serde(default, rename = "antiFeatures")]
    anti_features: HashMap<String, AntiFeature>,
}

#[derive(Default, Deserialize)]
struct AntiFeature {
    #[serde(default)]
    description: Best<String>,
}

#[derive(Deserialize)]
struct Package {
    metadata: Metadata,
    #[serde(default)]
    versions: HashMap<String, Release>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Metadata {
    name: Best<String>,
    summary: Best<String>,
    description: Best<String>,
    icon: Best<RepoFile>,
    author_name: Option<String>,
    license: Option<String>,
    categories: Vec<String>,
    last_updated: u64,
    preferred_signer: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct RepoFile {
    name: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    file: RepoFile,
    manifest: Manifest,
    #[serde(default)]
    release_channels: Vec<String>,
    #[serde(default)]
    anti_features: HashMap<String, IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Manifest {
    version_name: String,
    version_code: u64,
    nativecode: Vec<String>,
    uses_sdk: Option<UsesSdk>,
    signer: Option<Signer>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct UsesSdk {
    min_sdk_version: u32,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Signer {
    sha256: Vec<String>,
}

/// Processors whose programs run by themselves.
fn native_abis(arch: &str) -> &'static [&'static str] {
    if arch == "x86_64" {
        &["x86_64", "x86"]
    } else {
        &["arm64-v8a"]
    }
}

/// A name in the repository: one that cannot lead anywhere else.
fn safe_file(name: &str) -> bool {
    name.starts_with('/')
        && !name.split('/').any(|p| p == "..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=+".contains(c))
}

fn valid_package(name: &str) -> bool {
    name.contains('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The newest release this computer can run. On a PC one made for ARM only when there is no other:
/// Android translates it.
fn pick_release<'a>(p: &'a Package, arch: &str) -> Option<&'a Release> {
    let newest = |abis: &[&str], any: bool| {
        p.versions
            .values()
            .filter(|r| r.release_channels.is_empty())
            .filter(|r| r.manifest.uses_sdk.as_ref().is_none_or(|s| s.min_sdk_version <= API_LEVEL))
            .filter(|r| match (&p.metadata.preferred_signer, &r.manifest.signer) {
                (Some(want), Some(s)) => s.sha256.contains(want),
                _ => true,
            })
            .filter(|r| {
                let code = &r.manifest.nativecode;
                (any && code.is_empty()) || code.iter().any(|c| abis.contains(&c.as_str()))
            })
            .filter(|r| safe_file(&r.file.name) && r.file.name.ends_with(".apk") && is_sha256(&r.file.sha256))
            .max_by_key(|r| r.manifest.version_code)
    };
    newest(native_abis(arch), true).or_else(|| (arch == "x86_64").then(|| newest(&["arm64-v8a"], false))?)
}

pub fn parse_index(reader: impl Read, lang: &str, arch: &str) -> Result<Vec<App>, String> {
    LANG.with(|l| *l.borrow_mut() = lang.to_string());
    let index: Index = serde_json::from_reader(reader).map_err(|e| format!("F-Droid: {e}"))?;
    let warnings: HashMap<String, String> =
        index.repo.anti_features.into_iter().filter_map(|(k, v)| Some((k, plain_text(&v.description.0?)))).collect();
    let mut out: Vec<App> = Vec::with_capacity(index.packages.len());
    for (package, p) in &index.packages {
        let Some(r) = pick_release(p, arch) else { continue };
        if !valid_package(package) {
            continue;
        }
        let m = &p.metadata;
        let icon = m.icon.0.clone().filter(|i| safe_file(&i.name) && is_sha256(&i.sha256) && i.size <= MAX_ICON).unwrap_or_default();
        let mut warned: Vec<String> = r.anti_features.keys().filter_map(|k| warnings.get(k).cloned()).collect();
        warned.sort();
        let text = |b: &Best<String>| b.0.clone().unwrap_or_default();
        out.push(App {
            name: m.name.0.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| package.clone()),
            package: package.clone(),
            summary: text(&m.summary).trim().to_string(),
            description: plain_text(&text(&m.description)),
            developer: m.author_name.clone().unwrap_or_default(),
            license: m.license.clone().unwrap_or_default(),
            version: r.manifest.version_name.clone(),
            code: r.manifest.version_code,
            file: r.file.name.clone(),
            size: r.file.size,
            sha256: r.file.sha256.to_ascii_lowercase(),
            icon: icon.name,
            icon_sha256: icon.sha256.to_ascii_lowercase(),
            categories: m.categories.clone(),
            updated: m.last_updated,
            warnings: warned,
        });
    }
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.package.cmp(&b.package)));
    Ok(out)
}

/// Descriptions may hold simple HTML.
fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let tag: String =
            rest[1..].trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        let known = ["a", "b", "i", "u", "em", "strong", "br", "p", "ul", "ol", "li", "h1", "h2", "h3", "h4", "tt", "code", "big", "small", "font", "span", "div"];
        match rest.find('>').filter(|_| known.contains(&tag.as_str())) {
            Some(end) => {
                match tag.as_str() {
                    "br" | "p" | "h1" | "h2" | "h3" | "h4" | "ul" | "ol" | "div" => out.push('\n'),
                    "li" if !rest.starts_with("</") => out.push_str("\n• "),
                    _ => {}
                }
                rest = &rest[end + 1..];
            }
            None => {
                out.push('<');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    // At most one empty line in a row.
    let mut text = String::with_capacity(out.len());
    let mut empty = 0;
    for line in out.lines() {
        empty = if line.trim().is_empty() { empty + 1 } else { 0 };
        if empty < 2 {
            text.push_str(line.trim_end());
            text.push('\n');
        }
    }
    text.trim().to_string()
}

// ---- download ---------------------------------------------------------------------------------

fn cache_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".cache/favor-store/android")
}

fn catalogue_file() -> PathBuf {
    cache_dir().join("catalog.json")
}

fn arch() -> &'static str {
    std::env::consts::ARCH
}

/// The catalogue kept from the last time, and whether it is time for a new one.
pub fn cached(lang: &str) -> (Option<Catalogue>, bool) {
    let file = catalogue_file();
    let Some(c) = std::fs::File::open(&file)
        .ok()
        .and_then(|f| serde_json::from_reader::<_, Catalogue>(BufReader::new(f)).ok())
        .filter(|c| c.format == CACHE_FORMAT && c.arch == arch())
    else {
        return (None, true);
    };
    let old = std::fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > Duration::from_secs(24 * 3600));
    let stale = old || c.lang != lang;
    (Some(c), stale)
}

fn curl(url: &str, to: &Path, max: u64, seconds: u32) -> Result<(), String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--compressed", "--proto", "=https", "--proto-redir", "=https", "--retry", "2"])
        .args(["--connect-timeout", "20", "--max-time", &seconds.to_string(), "--max-filesize", &max.to_string(), "-o"])
        .arg(to)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

/// Downloads a file of the repository (`/name`): from F-Droid, from a mirror when F-Droid is slow
/// or silent, and from F-Droid again at whatever speed when the mirrors are no better.
/// `said` gets the bytes there so far.
fn download(name: &str, to: &Path, size: u64, sha256: &str, mut said: impl FnMut(u64)) -> Result<(), Trouble> {
    let mut worst = Trouble::Network;
    for (base, least) in std::iter::once((REPO, SLOW)).chain(MIRRORS.iter().map(|m| (*m, SLOW))).chain([(REPO, 1000)]) {
        let last = least != SLOW;
        let mut child = Command::new("curl")
            .args(["-fsSL", "--compressed", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "10"])
            .args(["--retry", if last { "3" } else { "0" }, "--speed-limit", &least.to_string()])
            .args(["--speed-time", if last { "60" } else { "6" }, "--max-filesize", &(size + 1).to_string(), "-o"])
            .arg(to)
            .arg(format!("{base}{name}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Trouble::Network)?;
        let ok = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s.success(),
                Ok(None) => {}
                Err(_) => break false,
            }
            said(std::fs::metadata(to).map_or(0, |m| m.len()));
            std::thread::sleep(Duration::from_millis(250));
        };
        // A mirror may still hold yesterday's file: the next server is asked then.
        if ok {
            if sha256_of(to).is_ok_and(|s| s.eq_ignore_ascii_case(sha256)) {
                return Ok(());
            }
            worst = Trouble::Damaged;
        }
        let _ = std::fs::remove_file(to);
    }
    Err(worst)
}

#[derive(Clone, Copy)]
enum Trouble {
    Network,
    Damaged,
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match f.read(&mut buf).map_err(|e| e.to_string())? {
            0 => break,
            n => h.update(&buf[..n]),
        }
    }
    Ok(hex(&h.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Result<Self, String> {
        use std::os::unix::fs::PermissionsExt;
        let parent = cache_dir();
        favor_config::create_user_dir(&parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        let dir = parent.join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // The Android service opens a package with the rights of the user.
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The value of `key` in a JAR manifest, in the section of `file` (`None`: the main one).
fn manifest_value(text: &str, file: Option<&str>, key: &str) -> Option<String> {
    // Long lines go on after a line break and a space.
    let text = text.replace("\r\n", "\n").replace("\n ", "");
    text.split("\n\n").enumerate().find_map(|(i, section)| {
        let value = |k: &str| section.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(": ").map(str::to_string));
        let right = match file {
            Some(f) => value("Name").as_deref() == Some(f),
            None => i == 0,
        };
        if right { value(key) } else { None }
    })
}

/// `entry.json` out of the signed `entry.jar`, or an error if F-Droid's own key did not sign it.
fn verified_entry(jar: &Path, dir: &Path) -> Result<Vec<u8>, String> {
    let bad = |what: &str| format!("F-Droid: {what}");
    let read = |name: &str| -> Result<Vec<u8>, String> {
        let out = Command::new("unzip").arg("-p").arg(jar).arg(name).stderr(Stdio::null()).output().map_err(|e| format!("unzip: {e}"))?;
        if out.status.success() && !out.stdout.is_empty() { Ok(out.stdout) } else { Err(bad(name)) }
    };
    let list = Command::new("unzip").arg("-Z1").arg(jar).output().map_err(|e| format!("unzip: {e}"))?;
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    let block = list
        .lines()
        .find(|n| n.starts_with("META-INF/") && n.ends_with(".RSA") && n[9..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
        .ok_or_else(|| bad("the catalogue is not signed"))?;
    let (sf, manifest, entry) = (read(&block.replace(".RSA", ".SF"))?, read("META-INF/MANIFEST.MF")?, read("entry.json")?);
    let (sf_file, block_file, cert_file) = (dir.join("sf"), dir.join("rsa"), dir.join("cert.pem"));
    std::fs::write(&sf_file, &sf).map_err(|e| e.to_string())?;
    std::fs::write(&block_file, read(block)?).map_err(|e| e.to_string())?;
    // The certificate has no authority above it: the signature is checked here, the certificate below.
    let ok = Command::new("openssl")
        .args(["cms", "-verify", "-inform", "DER", "-noverify", "-binary", "-in"])
        .arg(&block_file)
        .arg("-content")
        .arg(&sf_file)
        .arg("-signer")
        .arg(&cert_file)
        .args(["-out", "/dev/null"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return Err(bad("the signature of the catalogue is wrong"));
    }
    let der = Command::new("openssl")
        .args(["x509", "-outform", "DER", "-in"])
        .arg(&cert_file)
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("openssl: {e}"))?;
    if !der.status.success() || hex(&Sha256::digest(&der.stdout)) != REPO_CERT {
        return Err(bad("the catalogue is signed with another key"));
    }
    let sf = String::from_utf8_lossy(&sf).into_owned();
    if manifest_value(&sf, None, "SHA-256-Digest-Manifest").as_deref() != Some(favor_config::base64::encode(&Sha256::digest(&manifest)).as_str()) {
        return Err(bad("the catalogue was changed after signing"));
    }
    let manifest = String::from_utf8_lossy(&manifest).into_owned();
    if manifest_value(&manifest, Some("entry.json"), "SHA-256-Digest").as_deref() != Some(favor_config::base64::encode(&Sha256::digest(&entry)).as_str()) {
        return Err(bad("the catalogue was changed after signing"));
    }
    Ok(entry)
}

/// Downloads and checks the catalogue; `said` gets the part that is there (0..1). One no newer than `known` is not downloaded again.
pub fn refresh(lang: &str, known: Option<&Catalogue>, mut said: impl FnMut(f32)) -> Result<Option<Catalogue>, String> {
    let dir = TempDir::new("index")?;
    let jar = dir.0.join("entry.jar");
    if let Err(e) = curl(&format!("{REPO}/entry.jar"), &jar, 4 << 20, 30) {
        if !MIRRORS.iter().any(|m| curl(&format!("{m}/entry.jar"), &jar, 4 << 20, 30).is_ok()) {
            return Err(e);
        }
    }
    let entry: Entry = serde_json::from_slice(&verified_entry(&jar, &dir.0)?).map_err(|e| format!("F-Droid: {e}"))?;
    if let Some(k) = known {
        if entry.timestamp < k.timestamp {
            return Err("F-Droid: the catalogue is older than the one already here".into());
        }
        if entry.timestamp == k.timestamp && k.lang == lang {
            // Nothing new: ask again in a day.
            if let Ok(f) = std::fs::File::options().append(true).open(catalogue_file()) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
            return Ok(None);
        }
    }
    if !safe_file(&entry.index.name) || entry.index.size > MAX_INDEX {
        return Err("F-Droid: unexpected index".into());
    }
    let file = dir.0.join("index.json");
    let size = entry.index.size;
    download(&entry.index.name, &file, size, &entry.index.sha256, |got| said(got as f32 / size.max(1) as f32)).map_err(|t| match t {
        Trouble::Network => String::new(),
        Trouble::Damaged => "F-Droid: the index does not match its checksum".to_string(),
    })?;
    let apps = parse_index(BufReader::with_capacity(1 << 20, std::fs::File::open(&file).map_err(|e| e.to_string())?), lang, arch())?;
    let c = Catalogue { format: CACHE_FORMAT, lang: lang.into(), arch: arch().into(), timestamp: entry.timestamp, apps };
    let ready = dir.0.join("catalog.json");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&ready).map_err(|e| e.to_string())?);
    serde_json::to_writer(&mut out, &c).map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    let _ = std::fs::rename(&ready, catalogue_file());
    Ok(Some(c))
}

// ---- icons ------------------------------------------------------------------------------------

fn icon_file(app: &App) -> PathBuf {
    // Named by the contents: a new icon is a new file.
    cache_dir().join("icons").join(format!("{}.png", app.icon_sha256))
}

pub fn cached_icon(app: &App) -> Option<PathBuf> {
    (!app.icon.is_empty()).then(|| icon_file(app)).filter(|p| p.is_file())
}

/// Downloads the missing icons of `apps` in one go; `true` if there is something new to show.
pub fn fetch_icons(apps: &[App]) -> bool {
    let missing: Vec<&App> = apps.iter().filter(|a| !a.icon.is_empty() && !icon_file(a).is_file()).collect();
    if missing.is_empty() || favor_config::create_user_dir(&cache_dir().join("icons")).is_err() {
        return false;
    }
    static RUN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Ok(dir) = TempDir::new(&format!("icons{n}")) else { return false };
    let mut list = String::new();
    for (i, a) in missing.iter().enumerate() {
        list.push_str(&format!("url = \"{REPO}{}\"\noutput = \"{}\"\n", a.icon, dir.0.join(i.to_string()).display()));
    }
    let Ok(mut child) = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--parallel", "--parallel-max", "12"])
        .args(["--connect-timeout", "15", "--max-time", "120", "--max-filesize", &MAX_ICON.to_string(), "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut to) = child.stdin.take() {
        let _ = to.write_all(list.as_bytes());
    }
    let _ = child.wait();
    let mut new = false;
    for (i, a) in missing.iter().enumerate() {
        let got = dir.0.join(i.to_string());
        if sha256_of(&got).is_ok_and(|s| s == a.icon_sha256) && shrink(&got, &dir.0.join("small.png")).is_some() {
            new |= std::fs::rename(dir.0.join("small.png"), icon_file(a)).is_ok();
        }
    }
    new
}

/// Pictures of up to a few thousand points become 192 on a side.
fn shrink(from: &Path, to: &Path) -> Option<()> {
    let mut reader = image::ImageReader::open(from).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let img = if img.width().max(img.height()) > 192 { img.resize(192, 192, image::imageops::FilterType::Triangle) } else { img };
    img.to_rgba8().save_with_format(to, image::ImageFormat::Png).ok()
}

// ---- lists ------------------------------------------------------------------------------------

/// Well-known programs that open the section.
const FEATURED: &[&str] = &[
    "org.videolan.vlc",
    "org.schabi.newpipe",
    "app.organicmaps",
    "org.mozilla.fennec_fdroid",
    "de.danoeh.antennapod",
    "net.thunderbird.android",
    "org.kde.kdeconnect_tp",
    "com.nextcloud.client",
    "net.osmand.plus",
    "com.foobnix.pro.pdf.reader",
    "org.fossify.gallery",
    "com.github.libretube",
    "org.breezyweather",
    "com.aurora.store",
    "at.bitfire.davdroid",
    "com.termux",
];

/// Categories of F-Droid in the sections of the store: Internet, Games, Graphics and photo, Music
/// and video, Office, Developer tools, Utilities (1..=7, as in the sidebar).
fn section_of(category: &str) -> usize {
    match category {
        c if c.contains("Game") => 2,
        "Internet" | "Browser" | "Messaging" | "Email" | "News" | "Social Network" | "Forum" | "Voice & Video Chat"
        | "VPN & Proxy" | "Cloud Storage & File Sync" | "File Transfer" | "Phone & SMS" | "Download" | "AI Chat"
        | "DNS & Hosts" | "Remote Access" | "Connectivity" => 1,
        "Graphics" | "Camera" | "Draw" | "Gallery" | "Wallpaper" => 3,
        "Multimedia" | "Online Media Player" | "Local Media Player" | "Podcast" | "Radio" | "Music Practice Tool"
        | "Recorder" | "Cast" => 4,
        "Writing" | "Reading" | "Note" | "Task" | "Calendar & Agenda" | "Ebook Reader" | "Finance Manager"
        | "Text Editor" | "Translation & Dictionary" | "Contact" => 5,
        "Development" | "Terminal" => 6,
        _ => 7,
    }
}

/// `part` 0 is everything, the known ones first; then the newest of a section.
pub fn list<'a>(apps: &'a [App], part: usize, limit: usize) -> Vec<&'a App> {
    if part > 0 {
        return apps.iter().filter(|a| a.categories.iter().any(|c| section_of(c) == part)).take(limit).collect();
    }
    let mut out: Vec<&App> = FEATURED.iter().filter_map(|p| apps.iter().find(|a| a.package == *p)).collect();
    out.extend(apps.iter().filter(|a| !FEATURED.contains(&a.package.as_str())).take(limit.saturating_sub(out.len())));
    out
}

/// Names that begin with the words, then names with them inside, then descriptions.
pub fn search<'a>(apps: &'a [App], query: &str, limit: usize) -> Vec<&'a App> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, &App)> = apps
        .iter()
        .filter_map(|a| {
            let name = a.name.to_lowercase();
            let r = if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if name.contains(&q) || a.package.to_lowercase().contains(&q) {
                2
            } else if a.summary.to_lowercase().contains(&q) {
                3
            } else {
                return None;
            };
            Some((r, a))
        })
        .collect();
    hits.sort_by_key(|(r, _)| *r);
    hits.into_iter().take(limit).map(|(_, a)| a).collect()
}

// ---- Android ----------------------------------------------------------------------------------

fn droid_json(args: &[&str]) -> Option<serde_json::Value> {
    let out = Command::new("favor-droid").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

pub fn installed() -> Installed {
    let mut out = Installed::default();
    if let Some(s) = droid_json(&["status", "--json"]) {
        out.android = s["images_installed"].as_bool().unwrap_or(false);
    }
    for a in droid_json(&["list", "--json"]).as_ref().and_then(|l| l.as_array()).into_iter().flatten() {
        if let Some(p) = a["package"].as_str() {
            let v = Version { name: a["version"].as_str().unwrap_or("").into(), code: a["version_code"].as_u64().unwrap_or(0) };
            out.apps.insert(p.into(), v);
        }
    }
    out
}

pub enum Event {
    Progress(f32, String),
    Done,
    Failed(String),
}

/// One `@@KIND\tvalue` line of `favor-droid … --gui`.
fn gui_line(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix("@@")?.split_once('\t')
}

pub fn install(app: &App, mut report: impl FnMut(Event)) {
    if let Err(e) = try_install(app, &mut report) {
        report(Event::Failed(e));
        return;
    }
    report(Event::Done);
}

fn try_install(app: &App, report: &mut dyn FnMut(Event)) -> Result<(), String> {
    let dir = TempDir::new("apk")?;
    let file = dir.0.join(format!("{}.apk", app.package));
    report(Event::Progress(0.0, String::new()));
    let got = download(&app.file, &file, app.size, &app.sha256, |got| {
        let mb = |b: u64| b as f64 / 1_000_000.0;
        report(Event::Progress(0.5 * got as f32 / app.size.max(1) as f32, format!("{:.0} / {:.0} MB", mb(got), mb(app.size))));
    });
    got.map_err(|t| match t {
        Trouble::Network => favor_config::i18n::pick(
            "Не удалось скачать программу. Проверьте интернет.",
            "Could not download the program. Check the internet connection.",
            "Не вдалося завантажити програму. Перевірте інтернет.",
        ),
        Trouble::Damaged => favor_config::i18n::pick(
            "Скачанный файл повреждён: контрольная сумма не совпала.",
            "The downloaded file is damaged: its checksum does not match.",
            "Завантажений файл пошкоджено: контрольна сума не збігається.",
        ),
    })?;
    droid(&["install", "--gui"], Some(&file), 0.5, report)
}

pub fn remove(app: &App, mut report: impl FnMut(Event)) {
    report(Event::Progress(-1.0, app.name.clone()));
    match droid(&["uninstall", &app.package], None, 0.0, &mut report) {
        Ok(()) => report(Event::Done),
        Err(e) => report(Event::Failed(e)),
    }
}

/// Runs the Android service; its progress takes what is left after `from`.
fn droid(args: &[&str], file: Option<&Path>, from: f32, report: &mut dyn FnMut(Event)) -> Result<(), String> {
    let mut child = Command::new("favor-droid")
        .args(args)
        .args(file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("favor-droid: {e}"))?;
    let refusal = child.stderr.take().map(|e| std::thread::spawn(move || BufReader::new(e).lines().map_while(Result::ok).last()));
    let (mut stage, mut part, mut error) = (String::new(), 0.0f32, None);
    for line in child.stdout.take().into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)) {
        match gui_line(&line) {
            Some(("STAGE", s)) => stage = s.to_string(),
            Some(("PROGRESS", p)) => part = p.trim().parse::<f32>().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0,
            Some(("ERROR", e)) => error = Some(e.to_string()),
            _ => continue,
        }
        report(Event::Progress(from + (1.0 - from) * part, stage.clone()));
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    let last = refusal.and_then(|t| t.join().ok()).flatten();
    if ok && error.is_none() {
        return Ok(());
    }
    let said = error.or_else(|| last.map(|l| l.trim_start_matches("favor-droid: ").to_string())).filter(|e| !e.is_empty());
    Err(said.unwrap_or_else(|| {
        favor_config::i18n::pick("Android не смог установить программу.", "Android could not install the program.", "Android не зміг встановити програму.").into()
    }))
}

pub fn launch(app: &App) -> Result<(), String> {
    Command::new("favor-droid")
        .args(["run", &app.package])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("favor-droid: {e}"))
}

pub const ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#34D399"/><stop offset="1" stop-color="#0891B2"/></linearGradient></defs>
<rect x="6" y="6" width="116" height="116" rx="28" fill="url(#g)"/>
<g fill="none" stroke="#fff" stroke-width="7" stroke-linejoin="round" stroke-linecap="round" opacity="0.95"><path d="M64 34 L92 49 V80 L64 95 L36 80 V49 Z"/><path d="M36 49 L64 64 L92 49 M64 64 V95"/></g>
</svg>"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> String {
        let release = |code: u64, abi: &str, signer: &str, channel: &str| {
            format!(
                r#"{{"added":1,"file":{{"name":"/a_{code}.apk","sha256":"{}","size":5}},"manifest":{{"versionName":"{code}.0","versionCode":{code},"nativecode":[{abi}],"usesSdk":{{"minSdkVersion":21}},"signer":{{"sha256":["{signer}"]}}}},"releaseChannels":[{channel}],"antiFeatures":{{"Ads":{{}}}}}}"#,
                "a".repeat(64)
            )
        };
        let package = |versions: &[String]| {
            let v: Vec<String> = versions.iter().enumerate().map(|(i, r)| format!("\"{i}\":{r}")).collect();
            format!(
                r#"{{"metadata":{{"name":{{"en-US":"Notes","uk":"Нотатки"}},"summary":{{"de":"Notizen","en-US":"Small notes"}},"description":{{"en-US":"One<br>two &amp; <b>three</b> < 4"}},"icon":{{"en-US":{{"name":"/../x.png","sha256":"{}","size":1}}}},"categories":["Note"],"lastUpdated":7,"license":"MIT","preferredSigner":"good"}},"versions":{{{}}}}}"#,
                "b".repeat(64),
                v.join(",")
            )
        };
        format!(
            r#"{{"repo":{{"antiFeatures":{{"Ads":{{"name":{{"en-US":"Ads"}},"description":{{"en-US":"Has advertising","uk":"Є реклама"}}}}}}}},"packages":{{"org.a":{},"org.arm":{},"org.none":{}}}}}"#,
            package(&[
                release(1, r#""x86_64""#, "good", ""),
                release(3, r#""x86_64""#, "good", ""),
                release(4, r#""x86_64""#, "good", r#""Beta""#),
                release(5, r#""arm64-v8a""#, "good", ""),
                release(6, r#""x86_64""#, "other", ""),
            ]),
            package(&[release(2, r#""arm64-v8a""#, "good", "")]),
            package(&[release(2, r#""mips""#, "good", "")])
        )
    }

    #[test]
    fn takes_the_newest_release_that_runs_here() {
        let apps = parse_index(index().as_bytes(), "uk", "x86_64").unwrap();
        let names: Vec<&str> = apps.iter().map(|a| a.package.as_str()).collect();
        assert_eq!(names, ["org.a", "org.arm"]);
        assert_eq!(apps[0].code, 3);
        let arm = parse_index(index().as_bytes(), "uk", "aarch64").unwrap();
        assert_eq!(arm[0].code, 5);
    }

    #[test]
    fn texts_are_in_the_language_of_the_reader() {
        let a = parse_index(index().as_bytes(), "uk", "x86_64").unwrap().remove(0);
        assert_eq!(a.name, "Нотатки");
        assert_eq!(a.summary, "Small notes");
        assert_eq!(a.description, "One\ntwo & three < 4");
        assert_eq!(a.warnings, ["Є реклама"]);
        assert!(a.icon.is_empty(), "a path out of the repository is not taken");
    }

    #[test]
    fn updates_need_a_known_older_version() {
        let app = App { package: "org.a".into(), code: 5, ..Default::default() };
        let have = |code| Installed { apps: [("org.a".to_string(), Version { name: String::new(), code })].into(), ..Default::default() };
        assert!(have(4).updatable(&app));
        assert!(!have(5).updatable(&app));
        assert!(!have(0).updatable(&app));
        assert!(!Installed::default().updatable(&app));
    }

    #[test]
    fn jar_manifests() {
        let m = "Manifest-Version: 1.0\r\n\r\nName: entry.json\r\nSHA-256-Digest: abc\r\n def\r\n\r\n";
        assert_eq!(manifest_value(m, Some("entry.json"), "SHA-256-Digest").as_deref(), Some("abcdef"));
        assert_eq!(manifest_value(m, None, "SHA-256-Digest"), None);
    }

    #[test]
    fn known_names_come_first_in_a_search() {
        let app = |n: &str, s: &str| App { package: format!("org.{n}"), name: n.into(), summary: s.into(), ..Default::default() };
        let apps = [app("Player", "plays vlc lists"), app("MyVLC", ""), app("VLC", ""), app("VLC Remote", "")];
        let got: Vec<&str> = search(&apps, "vlc", 9).iter().map(|a| a.name.as_str()).collect();
        assert_eq!(got, ["VLC", "VLC Remote", "MyVLC", "Player"]);
    }
}
