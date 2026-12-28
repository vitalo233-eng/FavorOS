//! FavorOS's own programs that are not part of the system image: they come from our server and are updated there.
//!
//! The catalogue (`/store/favoros/catalog.json`) is signed with the key of the system's updates and carries the SHA-256 of
//! every package and picture. A package is one folder, `/var/lib/favoros/apps/<name>/<version>`; the link `current` beside
//! it names the version in use, so an update takes effect at once or not at all, and an open program keeps its files.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::winapps::{server_base_url, STORE_HEADER};
use favor_config::i18n::pick;

const CATALOG: &str = "/store/favoros/catalog.json";
/// Room left on the drive after an installation.
const SPARE: u64 = 256 << 20;

/// A file on the server, known by its checksum.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asset {
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub file: Asset,
    pub size: u64,
    /// Bytes on the drive once unpacked.
    pub installed: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Name of its folder and of its menu entry.
    pub slug: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub developer: String,
    pub version: String,
    pub license: String,
    /// Its page on the web; empty when it has none.
    pub site: String,
    /// The two colours of its card.
    pub colors: [u32; 2],
    pub icon: Asset,
    pub shots: Vec<Asset>,
    /// Exists for this processor.
    pub package: Package,
}

impl App {
    pub fn id(&self) -> String {
        format!("favor:{}", self.slug)
    }
}

pub enum Event {
    /// Bytes that are here, and of how many.
    Loading(u64, u64),
    Progress(f32, String),
    Done,
    Failed(String),
}

pub fn is_own(id: &str) -> bool {
    id.starts_with("favor:")
}

/// The text in the language `lang`, else in English.
fn localized(v: &Value, lang: &str) -> String {
    let short = lang.split(['_', '-']).next().unwrap_or(lang);
    [lang, short, "en"].iter().find_map(|k| v[*k].as_str()).or(v.as_str()).unwrap_or_default().to_string()
}

/// A word that is safe as the name of a folder.
fn plain(s: &str) -> Option<String> {
    let ok = !s.is_empty() && s.len() < 64 && !s.starts_with(['.', '-']) && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    ok.then(|| s.to_string())
}

fn asset(v: &Value) -> Option<Asset> {
    let (url, sha) = (v["url"].as_str()?, v["sha256"].as_str()?.to_ascii_lowercase());
    let ok = url.starts_with("/store/favoros/") && !url.contains("..") && sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then(|| Asset { url: url.into(), sha256: sha })
}

/// An address for the browser: https, and nothing that a shell or a browser would read as something else.
fn is_site(s: &str) -> bool {
    s.strip_prefix("https://").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_alphanumeric()) && r.chars().all(|c| c.is_ascii_alphanumeric() || "-._~/?#=&%".contains(c)))
}

/// Numbers of a version, for comparing.
fn numbers(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

fn system_version() -> String {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix("VERSION_ID=")).unwrap_or_default().trim_matches('"').to_string()
}

/// The programs for the processor `arch` that run on version `system` of FavorOS.
pub fn parse(v: &Value, lang: &str, arch: &str, system: &str) -> Vec<App> {
    let color = |v: &Value| v.as_str().and_then(|s| u32::from_str_radix(s.trim_start_matches('#'), 16).ok());
    let one = |a: &Value| -> Option<App> {
        let needs = numbers(a["system"].as_str().unwrap_or_default());
        if !system.is_empty() && numbers(system) < needs {
            return None;
        }
        let p = &a["packages"][arch];
        Some(App {
            slug: plain(a["id"].as_str()?)?,
            name: a["name"].as_str()?.to_string(),
            summary: localized(&a["summary"], lang),
            description: localized(&a["description"], lang),
            developer: a["developer"].as_str().unwrap_or("FavorOS").to_string(),
            version: plain(a["version"].as_str()?)?,
            license: a["license"].as_str().unwrap_or_default().to_string(),
            site: a["site"].as_str().filter(|s| is_site(s)).unwrap_or_default().to_string(),
            colors: [color(&a["colors"][0]).unwrap_or(0x38BDF8), color(&a["colors"][1]).unwrap_or(0x6366F1)],
            icon: asset(&a["icon"]).unwrap_or_default(),
            // Pictures of the program in the language of the system, else in English.
            shots: [lang, "en"].iter().find_map(|l| a["shots"][*l].as_array()).into_iter().flatten().filter_map(asset).collect(),
            package: Package { file: asset(p)?, size: p["size"].as_u64()?, installed: p["installed"].as_u64()? },
        })
    };
    v["apps"].as_array().into_iter().flatten().filter_map(one).collect()
}

fn curl(url: &str) -> Command {
    let mut c = Command::new("curl");
    c.args(["-fsSL", "-H", STORE_HEADER, "--connect-timeout", "15"]).arg(format!("{}{url}", server_base_url())).stdin(Stdio::null()).stderr(Stdio::null());
    c
}

fn get(url: &str) -> Option<Vec<u8>> {
    curl(url).args(["--max-time", "30"]).output().ok().filter(|o| o.status.success()).map(|o| o.stdout)
}

fn signed(data: &[u8], sig: &[u8]) -> bool {
    let sig = String::from_utf8_lossy(sig);
    #[cfg(test)]
    if let Some(key) = tests::KEY.get() {
        return favor_sys::signing::verify_with_keys(data, &sig, &[key]).is_ok();
    }
    favor_sys::signing::verify_update_signature(data, &sig).is_ok()
}

fn cache() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    home.join(".cache/favor-store/own")
}

fn read_catalog(data: &[u8], sig: &[u8], lang: &str) -> Option<Vec<App>> {
    signed(data, sig).then(|| serde_json::from_slice(data).ok()).flatten().map(|v| parse(&v, lang, std::env::consts::ARCH, &system_version()))
}

/// The catalogue of the last time: shown at once, and without a network.
pub fn cached(lang: &str) -> Vec<App> {
    let read = |n: &str| std::fs::read(cache().join(n)).ok();
    read("catalog.json").zip(read("catalog.json.sig")).and_then(|(d, s)| read_catalog(&d, &s, lang)).unwrap_or_default()
}

/// The catalogue from the server; None when it did not come or is not signed by us.
pub fn fetch(lang: &str) -> Option<Vec<App>> {
    let (data, sig) = (get(CATALOG)?, get(&format!("{CATALOG}.sig"))?);
    let apps = read_catalog(&data, &sig, lang)?;
    let _ = std::fs::create_dir_all(cache());
    let _ = std::fs::write(cache().join("catalog.json"), &data);
    let _ = std::fs::write(cache().join("catalog.json.sig"), &sig);
    Some(apps)
}

/// The catalogue as it is, before it is signed: for pictures of the store's pages only, nothing is installed from it.
pub fn unsigned(lang: &str) -> Vec<App> {
    get(CATALOG).and_then(|d| serde_json::from_slice(&d).ok()).map(|v| parse(&v, lang, std::env::consts::ARCH, "")).unwrap_or_default()
}

/// Where a picture is kept once it is here.
pub fn picture(a: &Asset) -> Option<PathBuf> {
    let ext = a.url.rsplit('.').next().filter(|e| matches!(*e, "png" | "jpg" | "svg"))?;
    Some(cache().join(format!("{}.{ext}", a.sha256)))
}

/// Downloads the pictures that are not here yet and drops those of catalogues of the past.
pub fn fetch_pictures(apps: &[App]) {
    let wanted: Vec<(PathBuf, &Asset)> = apps.iter().flat_map(|a| std::iter::once(&a.icon).chain(&a.shots)).filter_map(|a| Some((picture(a)?, a))).collect();
    let _ = std::fs::create_dir_all(cache());
    for (at, a) in &wanted {
        if at.is_file() {
            continue;
        }
        if let Some(data) = get(&a.url).filter(|d| hex(&Sha256::digest(d)) == a.sha256) {
            let part = at.with_extension("part");
            let _ = std::fs::write(&part, data).and_then(|()| std::fs::rename(&part, at));
        }
    }
    for e in std::fs::read_dir(cache()).into_iter().flatten().flatten() {
        let p = e.path();
        if !e.file_name().to_string_lossy().starts_with("catalog.json") && !wanted.iter().any(|(w, _)| *w == p) {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let (mut h, mut buf) = (Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(hex(&h.finalize())),
            n => h.update(&buf[..n]),
        }
    }
}

fn home_of(slug: &str) -> PathBuf {
    favor_config::favor_root().join("apps").join(slug)
}

fn installed_version(slug: &str) -> Option<String> {
    let link = std::fs::read_link(home_of(slug).join("current")).ok()?;
    home_of(slug).join(&link).join("run").is_file().then(|| link.to_string_lossy().into_owned())
}

/// Version in use of every program that is installed.
pub fn installed(apps: &[App]) -> HashMap<String, String> {
    apps.iter().filter_map(|a| Some((a.id(), installed_version(&a.slug)?))).collect()
}

/// Is a program from this folder open?
fn in_use(dir: &Path) -> bool {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| std::fs::read_link(e.path().join("exe")).is_ok_and(|p| p.starts_with(dir)))
}

/// Removes versions nobody uses any more and what broken installations left.
fn tidy(slug: &str) {
    let current = installed_version(slug);
    for e in std::fs::read_dir(home_of(slug)).into_iter().flatten().flatten() {
        let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
        if name != "current" && Some(&name) != current.as_ref() && !in_use(&p) {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

pub fn tidy_all() {
    for e in std::fs::read_dir(favor_config::favor_root().join("apps")).into_iter().flatten().flatten() {
        if let Some(slug) = e.file_name().to_str().and_then(plain) {
            tidy(&slug);
        }
    }
}

fn no_room() -> String {
    pick("Недостаточно места на диске.", "Not enough disk space.", "Недостатньо місця на диску.").into()
}

/// The package on this drive, checked. A download that broke off goes on where it stopped.
fn download(app: &App, report: &mut impl FnMut(Event)) -> Result<PathBuf, String> {
    let p = &app.package;
    let dir = favor_config::favor_root().join("apps/.download");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let at = dir.join(format!("{}-{}", app.slug, app.version));
    let have = |at: &Path| std::fs::metadata(at).map(|m| m.len()).unwrap_or(0);
    if have(&at) > p.size {
        let _ = std::fs::remove_file(&at);
    }
    if flat_free(&dir).is_some_and(|f| f < (p.size - have(&at)) + p.installed + SPARE) {
        return Err(no_room());
    }
    if have(&at) < p.size {
        // No limit on the time as a whole: only a connection that stands still is given up.
        let mut c = curl(&p.file.url);
        let mut child = c.args(["--speed-limit", "500", "--speed-time", "45", "--retry", "3", "-C", "-", "-o"]).arg(&at).stdout(Stdio::null()).spawn().map_err(|e| format!("curl: {e}"))?;
        let status = loop {
            if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                break s;
            }
            let done = have(&at).min(p.size);
            report(Event::Loading(done, p.size));
            std::thread::sleep(Duration::from_millis(200));
        };
        if !status.success() {
            return Err(pick(
                "Загрузка прервалась. Проверьте интернет и попробуйте ещё раз: она продолжится с того же места.",
                "The download broke off. Check the internet connection and try again: it goes on where it stopped.",
                "Завантаження перервалося. Перевірте інтернет і спробуйте ще раз: воно продовжиться з того самого місця.",
            )
            .into());
        }
    }
    report(Event::Progress(0.8, app.name.clone()));
    if sha256_of(&at).map_err(|e| e.to_string())? != p.file.sha256 {
        let _ = std::fs::remove_file(&at);
        return Err(pick("Загруженный файл повреждён. Попробуйте ещё раз.", "The downloaded file is damaged. Try again.", "Завантажений файл пошкоджено. Спробуйте ще раз.").into());
    }
    Ok(at)
}

fn flat_free(dir: &Path) -> Option<u64> {
    crate::flatpak::free_bytes(dir)
}

/// Unpacks the package into `to`.
fn unpack(app: &App, package: &Path, to: &Path, report: &mut impl FnMut(Event)) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    // A line for every 5 MB, counted in records of 10 KiB.
    let mut child = Command::new("tar")
        .args(["--zstd", "--strip-components=1", "--no-same-owner", "--checkpoint=512", "--checkpoint-action=echo=%u", "-xf"])
        .arg(package)
        .arg("-C")
        .arg(to)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("tar: {e}"))?;
    let mut last = String::new();
    for line in BufReader::new(child.stderr.take().ok_or("tar")?).lines().map_while(Result::ok) {
        match line.trim_start_matches("tar: ").trim().parse::<u64>() {
            Ok(n) => report(Event::Progress(0.8 + 0.18 * ((n * 10240) as f32 / app.package.installed.max(1) as f32).min(1.0), app.name.clone())),
            Err(_) => last = line,
        }
    }
    if !child.wait().is_ok_and(|s| s.success()) {
        return Err(if last.contains("No space left") { no_room() } else { last });
    }
    let version = std::fs::read_to_string(to.join("version")).unwrap_or_default();
    if version.trim() != app.version || !to.join("run").is_file() {
        return Err(format!("{}: {} != {}", app.name, version.trim(), app.version));
    }
    // On the drive before the link points to it: a power cut leaves the old version or the new one.
    if let Ok(f) = std::fs::File::open(to) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for the whole call.
        unsafe { libc::syncfs(f.as_raw_fd()) };
    }
    Ok(())
}

fn menu_entry(slug: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share/applications").join(format!("{slug}.desktop")))
}

/// The menu entry of the package with the paths of this installation; its words are translated in the package.
fn write_menu_entry(slug: &str) {
    let at = home_of(slug).join("current");
    let Some((entry, text)) = menu_entry(slug).zip(std::fs::read_to_string(at.join(format!("share/applications/{slug}.desktop"))).ok()) else { return };
    let text: String = text
        .lines()
        .map(|l| match l.split_once('=') {
            Some(("Exec", v)) => format!("Exec={}/run{}\n", at.display(), v.find(' ').map_or("", |i| &v[i..])),
            Some(("Icon", _)) => format!("Icon={}\n", at.join(format!("share/icons/hicolor/scalable/apps/{slug}.svg")).display()),
            _ => format!("{l}\n"),
        })
        .collect();
    if let Some(dir) = entry.parent() {
        let _ = favor_config::create_user_dir(dir);
    }
    if std::fs::write(&entry, text).is_ok() {
        crate::winapps::chown_if_root(&entry);
    }
}

fn try_install(app: &App, report: &mut impl FnMut(Event)) -> Result<(), String> {
    let home = home_of(&app.slug);
    tidy(&app.slug);
    if installed_version(&app.slug).as_deref() != Some(app.version.as_str()) {
        let package = download(app, report)?;
        let (new, to) = (home.join(format!(".new-{}", app.version)), home.join(&app.version));
        if let Err(e) = unpack(app, &package, &new, report) {
            let _ = std::fs::remove_dir_all(&new);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(&to);
        std::fs::rename(&new, &to).map_err(|e| e.to_string())?;
        let link = home.join(".current-new");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&app.version, &link).and_then(|()| std::fs::rename(&link, home.join("current"))).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&package);
    }
    write_menu_entry(&app.slug);
    tidy(&app.slug);
    Ok(())
}

/// Installs the version of the catalogue; over an older one this is the update.
pub fn install(app: &App, mut report: impl FnMut(Event)) {
    report(Event::Progress(-1.0, app.name.clone()));
    match try_install(app, &mut report) {
        Ok(()) => report(Event::Done),
        Err(e) => report(Event::Failed(e)),
    }
}

/// Removes the program; what the person made with it and its settings stay.
pub fn remove(app: &App, mut report: impl FnMut(Event)) {
    report(Event::Progress(-1.0, app.name.clone()));
    let home = home_of(&app.slug);
    if in_use(&home) {
        let s = pick("Программа открыта. Закройте её и попробуйте ещё раз.", "The program is open. Close it and try again.", "Програму відкрито. Закрийте її та спробуйте ще раз.");
        return report(Event::Failed(s.into()));
    }
    if let Some(p) = menu_entry(&app.slug) {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_file(home.join("current"));
    match std::fs::remove_dir_all(&home) {
        Err(e) if home.exists() => report(Event::Failed(e.to_string())),
        _ => report(Event::Done),
    }
}

pub fn launch(app: &App) -> Result<(), String> {
    let run = home_of(&app.slug).join("current/run");
    favor_fileops::apps::user_command(&[&run.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{}: {e}", app.name))
}

pub fn open_site(app: &App) {
    if !app.site.is_empty() {
        let _ = favor_fileops::apps::user_command(&["xdg-open", &app.site]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
}

pub fn search<'a>(apps: &'a [App], query: &str) -> Vec<&'a App> {
    let q = query.trim().to_lowercase();
    let hit = |s: &str| s.to_lowercase().contains(&q);
    apps.iter().filter(|a| !q.is_empty() && (hit(&a.name) || hit(&a.summary) || hit(&a.developer) || hit(&a.slug))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// The key the catalogue of the test is signed with.
    pub static KEY: OnceLock<String> = OnceLock::new();

    fn run(cmd: &str, dir: &Path) -> String {
        let o = Command::new("sh").args(["-ec", cmd]).current_dir(dir).output().unwrap();
        assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }

    /// Puts version `v` of a small program on the "server".
    fn publish(dir: &Path, v: &str, spoil: bool) {
        let arch = std::env::consts::ARCH;
        run(
            &format!(
                "rm -rf cut; mkdir -p cut/share/applications server/store/favoros; echo {v} > cut/version; printf '#!/bin/sh\\nexit\\n' > cut/run; chmod +x cut/run
                 printf '[Desktop Entry]\\nName=Cut\\nExec=cut %%F\\nIcon=cut\\nName[ru]=Кат\\n' > cut/share/applications/cut.desktop
                 cp $(readlink -f $(command -v bash)) cut/tool; head -c 9000000 /dev/urandom > cut/data
                 tar -c cut | zstd -q -f -o server/store/favoros/cut-{v}.tar.zst"
            ),
            dir,
        );
        let file = format!("server/store/favoros/cut-{v}.tar.zst");
        let (sha, size) = (sha256_of(&dir.join(&file)).unwrap(), std::fs::metadata(dir.join(&file)).unwrap().len());
        if spoil {
            run(&format!("printf x | dd of={file} bs=1 seek=100 conv=notrunc 2>/dev/null"), dir);
        }
        let json = format!(
            r##"{{"apps":[{{"id":"cut","name":"Cut","version":"{v}","summary":{{"en":"Edit","ru":"Монтаж"}},"colors":["#FB7185","#4F46E5"],
                "packages":{{"{arch}":{{"url":"/store/favoros/cut-{v}.tar.zst","sha256":"{sha}","size":{size},"installed":9100000}}}}}}]}}"##
        );
        std::fs::write(dir.join("server/store/favoros/catalog.json"), json).unwrap();
        run("openssl pkeyutl -sign -rawin -inkey k.pem -in server/store/favoros/catalog.json | od -An -tx1 -v | tr -d ' \\n' > server/store/favoros/catalog.json.sig", dir);
    }

    fn install_it(app: &App) -> Result<Vec<f32>, String> {
        let (mut steps, mut end) = (Vec::new(), None);
        install(app, |e| match e {
            Event::Progress(p, _) => steps.push(p),
            Event::Loading(..) => (),
            Event::Done => end = Some(Ok(())),
            Event::Failed(e) => end = Some(Err(e)),
        });
        end.unwrap().map(|()| steps)
    }

    #[test]
    fn catalogue_takes_only_what_fits_this_device() {
        let sha = "a".repeat(64);
        let app = |id: &str, url: &str, system: &str| {
            format!(r#"{{"id":"{id}","name":"N","version":"1.0","system":"{system}","packages":{{"x86_64":{{"url":"{url}","sha256":"{sha}","size":1,"installed":2}}}}}}"#)
        };
        let good = "/store/favoros/a.tar.zst";
        let list = [app("a", good, "0.7.5"), app("b", good, "0.8.0"), app("../c", good, ""), app("d", "https://else.where/x", ""), app("e", "/store/favoros/../x", "")];
        let v: Value = serde_json::from_str(&format!(r#"{{"apps":[{}]}}"#, list.join(","))).unwrap();
        let ids = |arch: &str, system: &str| parse(&v, "ru", arch, system).iter().map(App::id).collect::<Vec<_>>();
        assert_eq!(ids("x86_64", "0.7.10"), ["favor:a"]);
        assert_eq!(ids("x86_64", "0.8.0.12"), ["favor:a", "favor:b"]);
        assert!(ids("x86_64", "0.7.4").is_empty() && ids("aarch64", "0.8.0").is_empty());
    }

    /// The packages of os-builder/favor-cut/publish.sh before they go to the server:
    /// FAVOR_UPDATE_SERVER=file://…/pkg/site FAVOR_ROOT=… HOME=… cargo test -p favor-store real_packages -- --ignored
    #[test]
    #[ignore = "needs the folder made for the server"]
    fn real_packages() {
        let apps = fetch("ru").inspect(|_| println!("signed by the key of the updates")).unwrap_or_else(|| unsigned("ru"));
        assert!(!apps.is_empty());
        fetch_pictures(&apps);
        for a in &apps {
            let start = std::time::Instant::now();
            install_it(a).unwrap();
            assert_eq!(installed(&apps)[&a.id()], a.version);
            assert!(std::iter::once(&a.icon).chain(&a.shots).all(|p| picture(p).unwrap().is_file()));
            println!("{} {} in {:?}", a.name, a.version, start.elapsed());
        }
    }

    /// The whole way, with files in place of the server.
    #[test]
    fn site_is_a_plain_https_address() {
        assert!(is_site("https://favorcut.pp.ua/"));
        for bad in ["", "http://favorcut.pp.ua/", "https://", "https://-x", "https://a b", "https://a/$(x)", "https://a/;x", "file:///etc/passwd", "javascript:x"] {
            assert!(!is_site(bad), "{bad}");
        }
    }

    #[test]
    fn install_update_and_remove() {
        let dir = std::env::temp_dir().join(format!("favor-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        run("openssl genpkey -algorithm ed25519 -out k.pem", &dir);
        KEY.set(run("openssl pkey -pubout -in k.pem", &dir)).unwrap();
        std::env::set_var("FAVOR_UPDATE_SERVER", format!("file://{}", dir.join("server").display()));
        std::env::set_var("FAVOR_ROOT", dir.join("root"));
        std::env::set_var("HOME", dir.join("home"));
        let apps = dir.join("root/apps/cut");
        let entry = dir.join("home/.local/share/applications/cut.desktop");

        assert!(fetch("ru").is_none(), "no catalogue yet");
        publish(&dir, "1.0.0", false);
        let one = fetch("ru").unwrap().remove(0);
        assert_eq!((one.summary.as_str(), one.colors), ("Монтаж", [0xFB7185, 0x4F46E5]));
        // Half of the package is here already.
        run("mkdir -p root/apps/.download; head -c 4000000 server/store/favoros/cut-1.0.0.tar.zst > root/apps/.download/cut-1.0.0", &dir);
        let steps = install_it(&one).unwrap();
        assert!(steps.iter().any(|p| *p > 0.81), "no progress while unpacking: {steps:?}");
        assert_eq!(installed(&[one.clone()])["favor:cut"], "1.0.0");
        let text = std::fs::read_to_string(&entry).unwrap();
        assert!(text.contains(&format!("Exec={}/current/run %F\n", apps.display())) && text.contains("Name[ru]=Кат\n"), "{text}");
        assert!(!dir.join("root/apps/.download/cut-1.0.0").exists());

        // An update while the program is open: the open one keeps its files.
        let mut open = Command::new(apps.join("1.0.0/tool")).args(["-c", "read wait"]).stdin(Stdio::piped()).spawn().unwrap();
        publish(&dir, "1.1.0", true);
        let two = fetch("ru").unwrap().remove(0);
        assert!(install_it(&two).is_err(), "a damaged package was installed");
        assert_eq!(installed(&[two.clone()])["favor:cut"], "1.0.0");
        publish(&dir, "1.1.0", false);
        let two = fetch("ru").unwrap().remove(0);
        install_it(&two).unwrap();
        assert_eq!(installed(&[two.clone()])["favor:cut"], "1.1.0");
        assert!(apps.join("1.0.0/data").is_file());
        let mut failed = false;
        remove(&two, |e| failed |= matches!(e, Event::Failed(_)));
        assert!(failed && entry.is_file(), "removed while open");
        open.kill().unwrap();
        open.wait().unwrap();
        tidy_all();
        assert!(!apps.join("1.0.0").exists() && apps.join("1.1.0/run").is_file());

        // Without the server the last catalogue is shown; one signed by somebody else is not.
        std::fs::rename(dir.join("server"), dir.join("away")).unwrap();
        assert!(fetch("ru").is_none());
        assert_eq!(cached("ru").len(), 1);
        std::fs::write(cache().join("catalog.json"), r#"{"apps":[]} "#).unwrap();
        assert!(cached("ru").is_empty() && read_catalog(b"{\"apps\":[]}", b"00", "ru").is_none());
        remove(&two, |_| ());
        assert!(!apps.exists() && !entry.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
