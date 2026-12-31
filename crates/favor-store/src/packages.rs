//! Linux packages in the Store search: Arch Linux repositories and the AUR (official JSON
//! APIs, nothing to download first). Installs go through `favor-box get --gui`, so the distro
//! container stays invisible; ids look like `pkg:arch:name` / `pkg:aur:name`.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub version: String,
    /// "Arch Linux" or "AUR".
    pub source: String,
    pub url: String,
    pub license: String,
}

pub fn is_pkg(id: &str) -> bool {
    id.starts_with("pkg:")
}

/// (source, package) from `pkg:source:name`.
pub fn split(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix("pkg:")?.split_once(':')
}

fn get_json(url: &str) -> Option<Value> {
    let out = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--tlsv1.2", "--max-time", "12", url])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn enc(q: &str) -> String {
    q.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Packages that are libraries, headers, debug data … rather than programs.
fn looks_like_library(name: &str) -> bool {
    name.starts_with("lib") && !name.contains("office")
        || ["-devel", "-dev", "-debug", "-docs", "-doc", "-headers", "-git-debug"].iter().any(|s| name.ends_with(s))
        || name.starts_with("python-") || name.starts_with("perl-") || name.starts_with("ruby-")
        || name.starts_with("haskell-") || name.starts_with("rust-") || name.starts_with("go-")
        || name.starts_with("r-") || name.starts_with("node-") || name.starts_with("lua-") || name.starts_with("ocaml-")
}

pub fn parse_arch(v: &Value) -> Vec<Hit> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for r in v["results"].as_array().into_iter().flatten() {
        let name = r["pkgname"].as_str().unwrap_or_default().to_string();
        if name.is_empty() || looks_like_library(&name) || !seen.insert(name.clone()) {
            continue;
        }
        out.push(Hit {
            id: format!("pkg:arch:{name}"),
            summary: r["pkgdesc"].as_str().unwrap_or_default().to_string(),
            version: r["pkgver"].as_str().unwrap_or_default().to_string(),
            source: "Arch Linux".into(),
            url: r["url"].as_str().unwrap_or_default().to_string(),
            license: r["licenses"].as_array().and_then(|l| l.first()).and_then(|l| l.as_str()).unwrap_or_default().to_string(),
            name,
        });
    }
    out
}

pub fn parse_aur(v: &Value) -> Vec<Hit> {
    let mut rows: Vec<&Value> = v["results"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    rows.sort_by(|a, b| {
        b["Popularity"].as_f64().unwrap_or(0.0).partial_cmp(&a["Popularity"].as_f64().unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.into_iter()
        .filter(|r| r["OutOfDate"].is_null() || r["Popularity"].as_f64().unwrap_or(0.0) > 1.0)
        .filter_map(|r| {
            let name = r["Name"].as_str()?.to_string();
            (!looks_like_library(&name)).then(|| Hit {
                id: format!("pkg:aur:{name}"),
                summary: r["Description"].as_str().unwrap_or_default().to_string(),
                version: r["Version"].as_str().unwrap_or_default().to_string(),
                source: "AUR".into(),
                url: r["URL"].as_str().unwrap_or_default().to_string(),
                license: String::new(),
                name,
            })
        })
        .collect()
}

/// Searches Arch Linux and the AUR; exact-name matches first, at most `limit` hits.
pub fn search(query: &str, limit: usize) -> Vec<Hit> {
    let q = query.trim();
    if q.chars().count() < 2 {
        return vec![];
    }
    let arch = std::thread::spawn({
        let q = q.to_string();
        move || get_json(&format!("https://archlinux.org/packages/search/json/?q={}&arch=x86_64&arch=any", enc(&q))).map(|v| parse_arch(&v)).unwrap_or_default()
    });
    let aur = get_json(&format!("https://aur.archlinux.org/rpc/v5/search/{}?by=name-desc", enc(q))).map(|v| parse_aur(&v)).unwrap_or_default();
    let arch = arch.join().unwrap_or_default();
    let mut all: Vec<Hit> = arch.into_iter().take(limit).collect();
    let have: HashSet<String> = all.iter().map(|h| h.name.clone()).collect();
    all.extend(aur.into_iter().filter(|h| !have.contains(&h.name)));
    let ql = q.to_lowercase();
    all.sort_by_key(|h| {
        let n = h.name.to_lowercase();
        (if n == ql { 0 } else if n.starts_with(&ql) { 1 } else if n.contains(&ql) { 2 } else { 3 }, h.source != "Arch Linux")
    });
    all.truncate(limit);
    all
}

/// Package names installed in the Arch box (empty when the box does not exist yet).
pub fn installed() -> HashSet<String> {
    Command::new("favor-box")
        .args(["installed", "arch"])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect())
        .unwrap_or_default()
}

pub enum Event {
    Progress(f32, String),
    Done,
    Failed(String),
}

/// Installs / removes a package, reporting `favor-box --gui` events.
pub fn transaction(id: &str, remove: bool, mut report: impl FnMut(Event)) {
    let Some((source, name)) = split(id) else { return report(Event::Failed("bad id".into())) };
    let mut c = Command::new("favor-box");
    c.args(["get", "--gui"]);
    if remove {
        c.arg("--remove");
    }
    let child = c.args([source, name]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return report(Event::Failed(format!("favor-box: {e}"))),
    };
    let mut stage = String::new();
    let mut pct = 0.0f32;
    let mut failed = None;
    let mut done = false;
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let Some(rest) = line.strip_prefix("@@") else { continue };
            let f: Vec<&str> = rest.split('\t').collect();
            match f[0] {
                "STAGE" => stage = f.get(1).copied().unwrap_or("").to_string(),
                "PROGRESS" => pct = f.get(1).and_then(|v| v.parse::<f32>().ok()).unwrap_or(pct) / 100.0,
                "DONE" => done = true,
                "ERROR" => {
                    // The reason without the log path (favor-box adds it in the interface language).
                    let msg = f.get(1).copied().unwrap_or("");
                    let cut = [" Подробности:", " Details:", " Подробиці:"].iter().filter_map(|m| msg.find(m)).min().unwrap_or(msg.len());
                    failed = Some(msg[..cut].to_string())
                }
                _ => continue,
            }
            report(Event::Progress(pct, stage.clone()));
        }
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    // Success is a clean exit: a «DONE» line from a tool that then failed is not.
    let _ = done;
    match (ok, failed) {
        (_, Some(e)) if !e.is_empty() => report(Event::Failed(e)),
        (true, _) => report(Event::Done),
        (false, _) => report(Event::Failed(favor_config::i18n::pick("Не удалось", "Failed", "Не вдалося").into())),
    }
}

pub fn launch(id: &str) -> Result<(), String> {
    let (source, name) = split(id).ok_or("bad id")?;
    let b = if source == "aur" { "arch" } else { source };
    Command::new("favor-box").args(["launch", b, name]).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Why an installed package cannot start on this device (one for another processor, put in by an
/// older FavorOS). Asks the package manager: not for the interface's thread.
pub fn why_not(id: &str) -> Option<String> {
    let (source, name) = split(id)?;
    let b = if source == "aur" { "arch" } else { source };
    let out = Command::new("favor-box").args(["usable", b, name]).stderr(Stdio::null()).output().ok()?;
    let why = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.code() == Some(1) && !why.is_empty()).then_some(why)
}

/// A tile for packages without their own icon (before install).
pub const PACKAGE_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
<defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#38BDF8"/><stop offset="0.55" stop-color="#6366F1"/><stop offset="1" stop-color="#A855F7"/></linearGradient>
<linearGradient id="h" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".35"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient></defs>
<rect x="6" y="6" width="116" height="116" rx="28" fill="url(#g)"/><rect x="6" y="6" width="116" height="58" rx="28" fill="url(#h)"/>
<g fill="none" stroke="#fff" stroke-width="6" stroke-linejoin="round"><path d="M64 30 L96 46 L96 82 L64 98 L32 82 L32 46 Z"/><path d="M32 46 L64 62 L96 46 M64 62 L64 98"/></g>
</svg>"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_apis() {
        let arch: Value = serde_json::from_str(r#"{"results":[{"pkgname":"gimp","pkgdesc":"GNU Image Manipulation Program","pkgver":"3.0.2","url":"https://www.gimp.org","licenses":["GPL-3.0"]},{"pkgname":"libgimp","pkgdesc":"x","pkgver":"1"}]}"#).unwrap();
        let a = parse_arch(&arch);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].id, "pkg:arch:gimp");
        let aur: Value = serde_json::from_str(r#"{"results":[{"Name":"gimp-plugin","Description":"p","Version":"1","Popularity":0.5,"OutOfDate":null},{"Name":"google-chrome","Description":"browser","Version":"131","Popularity":20.0,"OutOfDate":null}]}"#).unwrap();
        let u = parse_aur(&aur);
        assert_eq!(u[0].name, "google-chrome");
        assert_eq!(split("pkg:aur:google-chrome"), Some(("aur", "google-chrome")));
        assert!(!is_pkg("org.gimp.GIMP"));
        assert_eq!(enc("vs code"), "vs+code");
    }
}
