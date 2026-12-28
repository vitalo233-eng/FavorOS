//! Flathub catalogue from the AppStream data Flatpak downloads
//! (`<installation>/appstream/flathub/x86_64/active/appstream.xml[.gz]` + cached icons).
//! Streaming parser: the full Flathub file is tens of megabytes, we keep only what the store shows.

use quick_xml::events::Event;
use quick_xml::Reader;
use std::io::BufRead;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogApp {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub developer: String,
    pub license: String,
    pub version: String,
    pub categories: Vec<String>,
    /// File name of the cached icon (`<id>.png`), resolved against the icon directories.
    pub icon: String,
    pub verified: bool,
}

/// Store sections (sidebar order). Keys of freedesktop main categories they include.
pub const SECTIONS: [&[&str]; 8] = [
    &[],                                   // Explore (featured)
    &["Network"],                          // Internet
    &["Game"],                             // Games
    &["Graphics"],                         // Graphics and photo
    &["AudioVideo", "Audio", "Video"],     // Music and video
    &["Office"],                           // Office
    &["Development"],                      // Developer tools
    &["Utility", "System", "Education", "Science"], // Utilities
];

/// Well-known apps shown first on «Explore» (when present in the catalogue).
pub const FEATURED: [&str; 16] = [
    "org.mozilla.firefox",
    "org.telegram.desktop",
    "com.valvesoftware.Steam",
    "org.libreoffice.LibreOffice",
    "com.obsproject.Studio",
    "org.videolan.VLC",
    "org.gimp.GIMP",
    "org.blender.Blender",
    "com.visualstudio.code",
    "com.discordapp.Discord",
    "org.kde.krita",
    "com.spotify.Client",
    "net.lutris.Lutris",
    "com.usebottles.bottles",
    "md.obsidian.Obsidian",
    "com.github.tchx84.Flatseal",
];

/// Attribute value with entities resolved.
fn attr(a: &quick_xml::events::attributes::Attribute) -> Result<String, ()> {
    a.normalized_value(quick_xml::XmlVersion::Explicit1_0).map(|v| v.into_owned()).map_err(|_| ())
}

const INLINE: [&str; 4] = ["em", "code", "b", "i"];

#[derive(Default)]
struct Pending {
    app: CatalogApp,
    name_lang: u8,
    summary_lang: u8,
    desc_default: Vec<String>,
    desc_lang: Vec<String>,
    is_app: bool,
    best_icon: u32,
}

/// 2 = exact UI language, 1 = untranslated default, 0 = other language (ignored).
fn lang_rank(attr: Option<&str>, lang: &str) -> u8 {
    match attr {
        None => 1,
        Some(l) if l == lang || l.split(['_', '-']).next() == Some(lang) => 2,
        Some(_) => 0,
    }
}

/// Parses AppStream XML. `lang` is the UI language ("ru", "uk", "en").
pub fn parse<R: BufRead>(input: R, lang: &str) -> Vec<CatalogApp> {
    let mut reader = Reader::from_reader(input);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut cur: Option<Pending> = None;
    // Path of element names inside the current component and the language of the text node.
    let mut stack: Vec<String> = Vec::new();
    let mut text = String::new();
    // xml:lang of every open element; children inherit (Flathub often tags the whole
    // <description> instead of each <p>).
    let mut langs: Vec<Option<String>> = Vec::new();
    let mut icon_attrs: (bool, u32) = (false, 0);
    let mut custom_key = String::new();

    loop {
        buf.clear();
        let Ok(ev) = reader.read_event_into(&mut buf) else { break };
        match ev {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "component" {
                    let ty = e
                        .try_get_attribute("type")
                        .ok()
                        .flatten()
                        .and_then(|a| attr(&a).ok())
                        .unwrap_or_default();
                    cur = Some(Pending { is_app: ty == "desktop-application" || ty == "desktop" || ty == "console-application", ..Default::default() });
                    stack.clear();
                    stack.push(name);
                    langs.clear();
                    langs.push(None);
                } else if cur.is_some() && INLINE.contains(&name.as_str()) {
                    // Inline markup inside a paragraph keeps the surrounding text.
                } else if cur.is_some() {
                    text.clear();
                    let own = e.try_get_attribute("xml:lang").ok().flatten().and_then(|a| attr(&a).ok());
                    langs.push(own.or_else(|| langs.last().cloned().flatten()));
                    if name == "icon" {
                        let cached = e
                            .try_get_attribute("type")
                            .ok()
                            .flatten()
                            .and_then(|a| attr(&a).ok())
                            .is_some_and(|v| v == "cached");
                        let h = e
                            .try_get_attribute("height")
                            .ok()
                            .flatten()
                            .and_then(|a| attr(&a).ok()?.parse::<u32>().ok())
                            .unwrap_or(64);
                        icon_attrs = (cached, h);
                    } else if name == "release" {
                        if let Some(p) = cur.as_mut().filter(|p| p.app.version.is_empty()) {
                            if let Some(v) = e.try_get_attribute("version").ok().flatten().and_then(|a| attr(&a).ok()) {
                                p.app.version = v;
                            }
                        }
                    } else if name == "value" {
                        custom_key = e
                            .try_get_attribute("key")
                            .ok()
                            .flatten()
                            .and_then(|a| attr(&a).ok())
                            .unwrap_or_default();
                    }
                    stack.push(name);
                }
            }
            Event::Empty(e) => {
                if let Some(p) = cur.as_mut() {
                    let name = e.local_name();
                    if name.as_ref() == b"release" && p.app.version.is_empty() {
                        if let Some(v) = e.try_get_attribute("version").ok().flatten().and_then(|a| attr(&a).ok()) {
                            p.app.version = v;
                        }
                    }
                }
            }
            Event::Text(t) => {
                if cur.is_some() {
                    if let Ok(s) = t.decode() {
                        text.push_str(&s);
                    }
                }
            }
            Event::GeneralRef(r) => {
                if cur.is_some() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        text.push(c);
                    } else if let Ok(n) = r.decode() {
                        text.push_str(match n.as_ref() {
                            "amp" => "&",
                            "lt" => "<",
                            "gt" => ">",
                            "quot" => "\"",
                            "apos" => "'",
                            _ => "",
                        });
                    }
                }
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "component" {
                    if let Some(mut p) = cur.take() {
                        let desc = if !p.desc_lang.is_empty() { p.desc_lang } else { p.desc_default };
                        p.app.description = desc.join("\n\n");
                        if p.is_app && !p.app.id.is_empty() && !p.app.name.is_empty() {
                            out.push(p.app);
                        }
                    }
                    continue;
                }
                let Some(p) = cur.as_mut() else { continue };
                if INLINE.contains(&name.as_str()) {
                    continue;
                }
                let parent = stack.len().checked_sub(2).and_then(|i| stack.get(i)).map(String::as_str);
                let rank = lang_rank(langs.last().cloned().flatten().as_deref(), lang);
                let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
                match (name.as_str(), parent) {
                    ("id", Some("component")) if p.app.id.is_empty() => p.app.id = value,
                    // The Flatpak ref is authoritative: `app/<id>/<arch>/<branch>`.
                    ("bundle", Some("component")) => {
                        if let Some(id) = value.strip_prefix("app/").and_then(|r| r.split('/').next()) {
                            p.app.id = id.to_string();
                        }
                    }
                    ("name", Some("component")) if rank > p.name_lang => {
                        p.app.name = value;
                        p.name_lang = rank;
                    }
                    ("summary", Some("component")) if rank > p.summary_lang => {
                        p.app.summary = value;
                        p.summary_lang = rank;
                    }
                    ("name", Some("developer")) | ("developer_name", Some("component")) if rank >= 1 && (p.app.developer.is_empty() || rank == 2) => {
                        p.app.developer = value
                    }
                    ("project_license", _) => p.app.license = value,
                    ("category", Some("categories")) => p.app.categories.push(value),
                    ("icon", Some("component")) if icon_attrs.0 && icon_attrs.1 >= p.best_icon => {
                        p.best_icon = icon_attrs.1;
                        p.app.icon = value;
                    }
                    ("value", Some("custom")) if custom_key == "flathub::verification::verified" => p.app.verified = value == "true",
                    ("p" | "li", _) if stack.iter().any(|s| s == "description") && !stack.iter().any(|s| s == "releases") => {
                        let item = if name == "li" { format!("• {value}") } else { value };
                        match rank {
                            2 => p.desc_lang.push(item),
                            1 => p.desc_default.push(item),
                            _ => {}
                        }
                    }
                    _ => {}
                }
                stack.pop();
                langs.pop();
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

/// Location of Flathub AppStream data inside a Flatpak installation directory.
pub fn appstream_dir(installation: &Path) -> PathBuf {
    installation.join("appstream/flathub").join(favor_config::arch::ARCH).join("active")
}

/// Loads the catalogue (plain or gzipped XML).
pub fn load(installation: &Path, lang: &str) -> Vec<CatalogApp> {
    let dir = appstream_dir(installation);
    if let Ok(f) = std::fs::File::open(dir.join("appstream.xml.gz")) {
        let gz = flate2::read::GzDecoder::new(f);
        return parse(std::io::BufReader::new(gz), lang);
    }
    if let Ok(f) = std::fs::File::open(dir.join("appstream.xml")) {
        return parse(std::io::BufReader::new(f), lang);
    }
    Vec::new()
}

/// Best cached icon file for an app (128 px preferred).
pub fn icon_path(installation: &Path, icon: &str) -> Option<PathBuf> {
    if icon.is_empty() {
        return None;
    }
    let dir = appstream_dir(installation).join("icons");
    ["128x128", "64x64"].iter().map(|s| dir.join(s).join(icon)).find(|p| p.is_file())
}

/// Apps of a store section, sorted: featured first (Explore) or verified then by name.
pub fn section(apps: &[CatalogApp], index: usize) -> Vec<&CatalogApp> {
    if index == 0 {
        let mut v: Vec<&CatalogApp> = FEATURED.iter().filter_map(|id| apps.iter().find(|a| a.id == *id)).collect();
        if v.len() < 12 {
            v.extend(apps.iter().filter(|a| a.verified && !FEATURED.contains(&a.id.as_str())).take(24 - v.len()));
        }
        return v;
    }
    let keys = SECTIONS.get(index).copied().unwrap_or(&[]);
    let mut v: Vec<&CatalogApp> = apps.iter().filter(|a| a.categories.iter().any(|c| keys.contains(&c.as_str()))).collect();
    v.sort_by(|a, b| b.verified.cmp(&a.verified).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// Case-insensitive search over name, summary, id and developer. Name matches rank first.
pub fn search<'a>(apps: &'a [CatalogApp], query: &str) -> Vec<&'a CatalogApp> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, &CatalogApp)> = apps
        .iter()
        .filter_map(|a| {
            let name = a.name.to_lowercase();
            let rank = if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if name.contains(&q) {
                2
            } else if a.summary.to_lowercase().contains(&q) || a.id.to_lowercase().contains(&q) || a.developer.to_lowercase().contains(&q) {
                3
            } else {
                return None;
            };
            Some((rank, a))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.verified.cmp(&a.1.verified)).then_with(|| a.1.name.cmp(&b.1.name)));
    hits.into_iter().map(|(_, a)| a).take(120).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<components version="0.8" origin="flathub">
  <component type="desktop-application">
    <id>org.gnome.Calculator</id>
    <name>Calculator</name>
    <name xml:lang="ru">Калькулятор</name>
    <name xml:lang="de">Rechner</name>
    <summary>Perform arithmetic &amp; more</summary>
    <summary xml:lang="ru">Арифметика и не только</summary>
    <description>
      <p>Calculator is an application that solves equations.</p>
      <p xml:lang="ru">Калькулятор <em>решает</em> уравнения.</p>
      <ul><li>Fast</li><li xml:lang="ru">Быстрый</li></ul>
    </description>
    <description xml:lang="de"><p>Rechner löst Gleichungen.</p></description>
    <icon type="remote" height="128" width="128">https://example/x.png</icon>
    <icon type="cached" height="64" width="64">org.gnome.Calculator.png</icon>
    <icon type="cached" height="128" width="128">org.gnome.Calculator.png</icon>
    <categories><category>Utility</category><category>GTK</category></categories>
    <developer id="org.gnome"><name>The GNOME Project</name></developer>
    <project_license>GPL-3.0-or-later</project_license>
    <releases><release version="47.1" timestamp="1"/><release version="47.0" timestamp="0"/></releases>
    <custom><value key="flathub::verification::verified">true</value></custom>
  </component>
  <component type="runtime"><id>org.gnome.Platform</id><name>GNOME</name></component>
  <component type="desktop-application">
    <id>org.telegram.desktop</id>
    <name>Telegram</name>
    <bundle type="flatpak">app/org.telegram.desktop/x86_64/stable</bundle>
    <releases><release version="5.9" timestamp="2"><description><p>Fixes</p></description></release></releases>
  </component>
  <component type="desktop-application">
    <id>org.mozilla.firefox.desktop</id>
    <bundle type="flatpak">app/org.mozilla.firefox/x86_64/stable</bundle>
    <name>Firefox</name>
    <summary>Fast, Private &#38; Safe Web Browser</summary>
    <developer_name>Mozilla</developer_name>
    <categories><category>Network</category></categories>
  </component>
</components>"#;

    #[test]
    fn parses_localised_fields() {
        let apps = parse(SAMPLE.as_bytes(), "ru");
        assert_eq!(apps.len(), 3, "runtime is skipped");
        assert_eq!(apps[1].id, "org.telegram.desktop");
        assert_eq!(apps[1].version, "5.9");
        assert_eq!(apps[1].description, "", "release notes are not the app description");
        let c = &apps[0];
        assert_eq!(c.id, "org.gnome.Calculator");
        assert_eq!(c.name, "Калькулятор");
        assert_eq!(c.summary, "Арифметика и не только");
        assert_eq!(c.description, "Калькулятор решает уравнения.\n\n• Быстрый");
        assert_eq!(c.developer, "The GNOME Project");
        assert_eq!(c.version, "47.1");
        assert_eq!(c.license, "GPL-3.0-or-later");
        assert_eq!(c.icon, "org.gnome.Calculator.png");
        assert_eq!(c.categories, vec!["Utility", "GTK"]);
        assert!(c.verified);
        let f = &apps[2];
        assert_eq!(f.id, "org.mozilla.firefox");
        assert_eq!(f.summary, "Fast, Private & Safe Web Browser");
        assert_eq!(f.developer, "Mozilla");
    }

    #[test]
    fn english_falls_back_to_default() {
        let apps = parse(SAMPLE.as_bytes(), "en");
        assert_eq!(apps[0].name, "Calculator");
        assert_eq!(apps[0].summary, "Perform arithmetic & more");
        assert_eq!(apps[0].description, "Calculator is an application that solves equations.\n\n• Fast");
    }

    #[test]
    fn sections_and_search() {
        let apps = parse(SAMPLE.as_bytes(), "en");
        assert_eq!(section(&apps, 1).len(), 1);
        assert_eq!(section(&apps, 7)[0].id, "org.gnome.Calculator");
        assert_eq!(section(&apps, 0)[0].id, "org.mozilla.firefox");
        assert_eq!(search(&apps, "fire")[0].id, "org.mozilla.firefox");
        assert_eq!(search(&apps, "equations").len(), 0, "description is not searched");
        assert_eq!(search(&apps, "gnome")[0].id, "org.gnome.Calculator");
    }
}
