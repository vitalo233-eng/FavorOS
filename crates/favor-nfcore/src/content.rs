//! What the records of a tag mean to a person, and records made of it. The text was written by
//! somebody else: it is shortened and cleaned before it is shown, and only links with a known
//! scheme can be opened.

use serde::{Deserialize, Serialize};

use crate::ndef::{self, Record, ABSOLUTE_URI, EXTERNAL, MEDIA, WELL_KNOWN};

const MAX_LINK: usize = 2048;
const MAX_TEXT: usize = 16 * 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Link { url: String, title: String },
    Text { text: String },
    Contact(Contact),
    Wifi { name: String, password: String, #[serde(default)] kind: WifiKind },
    Phone { number: String },
    Sms { number: String, text: String },
    Mail { to: String, subject: String, text: String },
    /// Degrees as they are written: digits, a sign, a dot.
    Place { lat: String, lon: String, name: String },
    /// An Android program the tag asks for.
    App { package: String },
    /// Something this system does not read, or a link with a scheme that is not opened.
    Other { what: String, size: usize },
}

/// Without the password: this may end up in a log.
impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Link { .. } => "Link",
            Self::Text { .. } => "Text",
            Self::Contact(_) => "Contact",
            Self::Wifi { .. } => "Wifi",
            Self::Phone { .. } => "Phone",
            Self::Sms { .. } => "Sms",
            Self::Mail { .. } => "Mail",
            Self::Place { .. } => "Place",
            Self::App { .. } => "App",
            Self::Other { .. } => "Other",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiKind {
    #[default]
    Personal,
    Open,
    /// WEP or a network of a company: cannot be joined from a tag.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Contact {
    pub name: String,
    pub phones: Vec<String>,
    pub mails: Vec<String>,
    pub company: String,
    pub site: String,
    pub address: String,
}

/// NFC Forum URI Record Type Definition 1.0, table 3.
const PREFIXES: [&str; 36] = [
    "", "http://www.", "https://www.", "http://", "https://", "tel:", "mailto:", "ftp://anonymous:anonymous@", "ftp://ftp.", "ftps://",
    "sftp://", "smb://", "nfs://", "ftp://", "dav://", "news:", "telnet://", "imap:", "rtsp://", "urn:", "pop:", "sip:", "sips:", "tftp:",
    "btspp://", "btl2cap://", "btgoep://", "tcpobex://", "irdaobex://", "file://", "urn:epc:id:", "urn:epc:tag:", "urn:epc:pat:",
    "urn:epc:raw:", "urn:epc:", "urn:nfc:",
];

/// Marks that turn text around or are not seen at all: a link could look like another one.
fn is_hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// One line for the screen.
pub fn line(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c }).filter(|c| !is_hidden(*c)).take(max) {
        if c != ' ' || !out.ends_with(' ') {
            out.push(c);
        }
    }
    out.trim().to_string()
}

fn lines(s: &str) -> String {
    let s: String = s.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || *c == '\t' || !is_hidden(*c)).take(MAX_TEXT).collect();
    s.trim_end().to_string()
}

/// A link that may be opened in the browser: http or https with a host, nothing hidden in it.
pub fn is_web(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")) && url.len() <= MAX_LINK && !host(url).is_empty() && !url.chars().any(|c| is_hidden(c) || c.is_whitespace() || "\"<>\\^`{|}".contains(c))
}

/// Where a link leads: the host with its port, without the name that may stand before it.
pub fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |r| r.1);
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    place.rsplit('@').next().unwrap_or_default()
}

/// The host is not what it seems: a name before it, or letters of another alphabet in it.
pub fn is_odd(url: &str) -> bool {
    let rest = url.split_once("://").map_or("", |r| r.1);
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    place.contains('@') || !place.is_ascii() || place.to_ascii_lowercase().split('.').any(|p| p.starts_with("xn--"))
}

fn percent_decoded(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

fn asked(query: &str, name: &str) -> String {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| percent_decoded(v)).unwrap_or_default()
}

fn number(s: &str) -> String {
    percent_decoded(s).chars().filter(|c| c.is_ascii_digit() || "+*#".contains(*c)).take(32).collect()
}

fn degrees(s: &str, most: f64) -> Option<String> {
    let s = s.trim();
    let plain = !s.is_empty() && s.len() <= 24 && s.chars().all(|c| c.is_ascii_digit() || "+-.".contains(c));
    (plain && s.parse::<f64>().ok()?.abs() <= most).then(|| s.trim_start_matches('+').to_string())
}

fn of_link(url: &str) -> Content {
    let other = || Content::Other { what: line(url, 80), size: url.len() };
    let Some((scheme, rest)) = url.split_once(':').filter(|_| url.len() <= MAX_LINK) else { return other() };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" if is_web(url) => Content::Link { url: url.into(), title: String::new() },
        "tel" if !number(rest).is_empty() => Content::Phone { number: number(rest) },
        "sms" | "smsto" if !number(path).is_empty() => Content::Sms { number: number(path), text: lines(&asked(query, "body")) },
        "mailto" if path.contains('@') => Content::Mail { to: line(&percent_decoded(path), 254), subject: line(&asked(query, "subject"), 200), text: lines(&asked(query, "body")) },
        "geo" => {
            let mut at = path.split(';').next().unwrap_or_default().split(',');
            let there = |at: &mut std::str::Split<char>| Some((degrees(at.next()?, 90.0)?, degrees(at.next()?, 180.0)?));
            let q = asked(query, "q");
            let (mut found, mut name) = (there(&mut at), q.clone());
            // geo:0,0?q=50.45,30.52(Kyiv) — the way Android writes a named place.
            if let Some((point, label)) = q.split_once('(') {
                name = label.trim_end_matches(')').into();
                found = there(&mut point.split(',')).or(found);
            } else if let Some(p) = there(&mut q.split(',')) {
                (found, name) = (Some(p), String::new());
            }
            found.map_or_else(other, |(lat, lon)| Content::Place { lat, lon, name: line(&name, 100) })
        }
        _ => other(),
    }
}

fn uri(p: &[u8]) -> Option<String> {
    let (code, rest) = p.split_first()?;
    Some(format!("{}{}", PREFIXES.get(usize::from(*code)).unwrap_or(&""), std::str::from_utf8(rest).ok()?))
}

fn text(p: &[u8]) -> Option<String> {
    let (status, rest) = p.split_first()?;
    let body = rest.get(usize::from(status & 0x3f)..)?;
    if status & 0x80 == 0 {
        return Some(String::from_utf8_lossy(body).into_owned());
    }
    let little = body.starts_with(&[0xff, 0xfe]);
    let units: Vec<u16> = body.chunks_exact(2).map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
    Some(String::from_utf16_lossy(&units))
}

/// A link with a title and maybe a picture, in a message of its own.
fn smart_poster(p: &[u8]) -> Option<Content> {
    let inner = ndef::parse(p).ok()?;
    let url = inner.iter().find(|r| r.format == WELL_KNOWN && r.kind == b"U").and_then(|r| uri(&r.payload))?;
    let named = inner.iter().find(|r| r.format == WELL_KNOWN && r.kind == b"T").and_then(|r| text(&r.payload)).unwrap_or_default();
    Some(match of_link(&url) {
        Content::Link { url, .. } => Content::Link { url, title: line(&named, 120) },
        Content::Place { lat, lon, name } if name.is_empty() => Content::Place { lat, lon, name: line(&named, 100) },
        c => c,
    })
}

/// Wi-Fi Simple Configuration: attributes of two bytes, lengths of two bytes.
struct Attributes<'a>(&'a [u8]);

impl<'a> Iterator for Attributes<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let h = self.0.get(..4)?;
        let (id, len) = (u16::from_be_bytes([h[0], h[1]]), usize::from(u16::from_be_bytes([h[2], h[3]])));
        let v = self.0.get(4..4 + len)?;
        self.0 = &self.0[4 + len..];
        Some((id, v))
    }
}

const CREDENTIAL: u16 = 0x100e;
const SSID: u16 = 0x1045;
const AUTH: u16 = 0x1003;
const CIPHER: u16 = 0x100f;
const KEY: u16 = 0x1027;
const INDEX: u16 = 0x1026;
const MAC: u16 = 0x1020;

fn wifi(p: &[u8]) -> Option<Content> {
    let inside = Attributes(p).find(|a| a.0 == CREDENTIAL)?.1;
    let of = |id| Attributes(inside).find(|a| a.0 == id).map(|a| a.1);
    let name = std::str::from_utf8(of(SSID)?).ok().filter(|n| !n.is_empty() && n.len() <= 32 && !n.chars().any(is_hidden))?.to_string();
    let password = std::str::from_utf8(of(KEY).unwrap_or_default()).ok()?.trim_end_matches('\0').to_string();
    let auth = of(AUTH).and_then(|a| a.try_into().ok()).map_or(0, u16::from_be_bytes);
    let good = password.len() >= 8 && password.len() <= 63 && password.bytes().all(|b| (0x20..0x7f).contains(&b));
    let kind = match auth {
        // WPA, WPA2 and WPA3 of a home, alone or together.
        a if a & 0x0062 != 0 && good => WifiKind::Personal,
        1 if password.is_empty() => WifiKind::Open,
        _ => WifiKind::Unsupported,
    };
    Some(Content::Wifi { name, password, kind })
}

fn wifi_payload(name: &str, password: &str) -> Vec<u8> {
    let attribute = |id: u16, v: &[u8]| [&id.to_be_bytes()[..], &(v.len() as u16).to_be_bytes(), v].concat();
    let (auth, cipher) = if password.is_empty() { (1u16, 1u16) } else { (0x20, 8) };
    let inside = [
        attribute(INDEX, &[1]),
        attribute(SSID, name.as_bytes()),
        attribute(AUTH, &auth.to_be_bytes()),
        attribute(CIPHER, &cipher.to_be_bytes()),
        attribute(KEY, password.as_bytes()),
        attribute(MAC, &[0xff; 6]),
    ];
    attribute(CREDENTIAL, &inside.concat())
}

fn unescaped(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        out.push(match (c, c == '\\') {
            (_, true) => match it.next() {
                Some('n' | 'N') => '\n',
                Some(c) => c,
                None => break,
            },
            (c, _) => c,
        });
    }
    out
}

pub fn contact(vcard: &str) -> Option<Contact> {
    // A line that begins with a space goes on from the one before.
    let whole = vcard.replace("\r\n", "\n").replace("\n ", "").replace("\n\t", "");
    if !whole.trim_start().get(..11)?.eq_ignore_ascii_case("BEGIN:VCARD") {
        return None;
    }
    let mut c = Contact::default();
    let mut parts = String::new();
    for l in whole.lines().take(400) {
        let Some((key, value)) = l.split_once(':') else { continue };
        let key = key.split(';').next().unwrap_or_default();
        let key = key.rsplit('.').next().unwrap_or_default().to_ascii_uppercase();
        let joined = || line(&value.split(';').map(unescaped).filter(|p| !p.trim().is_empty()).collect::<Vec<_>>().join(", "), 200);
        let plain = || line(&unescaped(value), 200);
        match key.as_str() {
            "FN" => c.name = plain(),
            // Family name; given name; …
            "N" => {
                let p: Vec<String> = value.split(';').map(|p| line(&unescaped(p), 100)).collect();
                let get = |i: usize| p.get(i).cloned().unwrap_or_default();
                parts = line(&format!("{} {} {}", get(1), get(2), get(0)), 200);
            }
            "TEL" if c.phones.len() < 8 => c.phones.extend(Some(number(value.trim_start_matches("tel:"))).filter(|n| !n.is_empty())),
            "EMAIL" if c.mails.len() < 8 => c.mails.extend(Some(plain()).filter(|m| m.contains('@'))),
            "ORG" => c.company = joined(),
            "ADR" => c.address = joined(),
            "URL" if is_web(value.trim()) => c.site = value.trim().into(),
            _ => {}
        }
    }
    if c.name.is_empty() {
        c.name = parts;
    }
    if c.name.is_empty() {
        c.name = [&c.company].into_iter().chain(&c.phones).chain(&c.mails).find(|s| !s.is_empty())?.clone();
    }
    Some(c)
}

/// vCard 3.0 of what was understood, not a copy of what came.
pub fn vcard(c: &Contact) -> String {
    let q = |s: &str| s.replace('\r', "").replace('\\', "\\\\").replace('\n', "\\n").replace(',', "\\,").replace(';', "\\;");
    let mut out = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{0}\r\nN:;{0};;;\r\n", q(&c.name));
    let mut add = |key: &str, v: String| {
        if !v.is_empty() {
            out.push_str(&format!("{key}:{v}\r\n"));
        }
    };
    c.phones.iter().for_each(|p| add("TEL", p.clone()));
    c.mails.iter().for_each(|m| add("EMAIL", q(m)));
    add("ORG", q(&c.company));
    add("ADR", if c.address.is_empty() { String::new() } else { format!(";;{};;;;", q(&c.address)) });
    add("URL", c.site.clone());
    out.push_str("END:VCARD\r\n");
    out
}

fn of_record(r: &Record) -> Content {
    let kind = String::from_utf8_lossy(&r.kind).to_ascii_lowercase();
    let read = match (r.format, kind.split(';').next().unwrap_or_default().trim()) {
        (WELL_KNOWN, "u") => uri(&r.payload).map(|u| of_link(&u)),
        (WELL_KNOWN, "t") => text(&r.payload).map(|t| Content::Text { text: lines(&t) }),
        (WELL_KNOWN, "sp") => smart_poster(&r.payload),
        (ABSOLUTE_URI, _) => std::str::from_utf8(&r.kind).ok().map(of_link),
        (MEDIA, "application/vnd.wfa.wsc") => wifi(&r.payload),
        (MEDIA, "text/vcard" | "text/x-vcard" | "text/directory") => contact(&String::from_utf8_lossy(&r.payload)).map(Content::Contact),
        (MEDIA, "text/plain") => Some(Content::Text { text: lines(&String::from_utf8_lossy(&r.payload)) }),
        (EXTERNAL, "android.com:pkg") => std::str::from_utf8(&r.payload)
            .ok()
            .filter(|p| p.len() <= 200 && p.contains('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || "._".contains(c)))
            .map(|p| Content::App { package: p.into() }),
        _ => None,
    };
    read.unwrap_or_else(|| Content::Other { what: line(&String::from_utf8_lossy(&r.kind), 80), size: r.payload.len() })
}

pub fn read(records: &[Record]) -> Vec<Content> {
    records.iter().map(of_record).collect()
}

/// The contents of a message; one that is broken has none.
pub fn of_message(message: &[u8]) -> Vec<Content> {
    ndef::parse(message).map(|r| read(&r)).unwrap_or_default()
}

/// Why it cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrong {
    Link,
    Empty,
    WifiName,
    WifiPassword,
    Phone,
    Mail,
    Place,
    TooLong,
}

fn mail_link(to: &str, subject: &str, text: &str) -> String {
    let more: Vec<String> = [("subject", subject), ("body", text)].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={}", percent_encoded(v))).collect();
    let to = percent_encoded(to.trim());
    if more.is_empty() { format!("mailto:{to}") } else { format!("mailto:{to}?{}", more.join("&")) }
}

/// What opens it after the person agreed: always http, https or mailto.
pub fn to_open(c: &Content) -> Option<String> {
    match c {
        Content::Link { url, .. } => is_web(url).then(|| url.clone()),
        Content::Mail { to, subject, text } => is_mail(to).then(|| mail_link(to, subject, text)),
        Content::Place { lat, lon, .. } => Some(format!("https://www.openstreetmap.org/?mlat={0}&mlon={1}#map=17/{0}/{1}", degrees(lat, 90.0)?, degrees(lon, 180.0)?)),
        Content::App { package } => Some(format!("https://play.google.com/store/apps/details?id={package}")),
        _ => None,
    }
}

fn link_record(url: &str) -> Record {
    // The longest beginning that fits, `https://www.` before `https://`.
    let short = PREFIXES.iter().enumerate().filter(|(_, p)| url.starts_with(**p)).max_by_key(|(_, p)| p.len());
    let (code, len) = short.map_or((0, 0), |(i, p)| (i, p.len()));
    Record::new(WELL_KNOWN, b"U", [&[code as u8], &url.as_bytes()[len..]].concat())
}

/// The record of what a person wrote.
pub fn write(c: &Content) -> Result<Record, Wrong> {
    Ok(match c {
        Content::Link { url, .. } => {
            let url = url.trim();
            let whole = if url.contains("://") { url.to_string() } else { format!("https://{url}") };
            if !is_web(&whole) || !host(&whole).contains(['.', ':']) && host(&whole) != "localhost" {
                return Err(Wrong::Link);
            }
            link_record(&whole)
        }
        Content::Text { text } if text.trim().is_empty() => return Err(Wrong::Empty),
        Content::Text { text } if text.len() > MAX_TEXT => return Err(Wrong::TooLong),
        Content::Text { text } => Record::new(WELL_KNOWN, b"T", [b"\x02en", text.as_bytes()].concat()),
        Content::Contact(c) if c.name.trim().is_empty() => return Err(Wrong::Empty),
        Content::Contact(c) => {
            if c.mails.iter().any(|m| !is_mail(m)) {
                return Err(Wrong::Mail);
            }
            if c.phones.iter().any(|p| number(p).is_empty()) {
                return Err(Wrong::Phone);
            }
            let mut c = c.clone();
            if !c.site.is_empty() {
                c.site = if c.site.contains("://") { c.site } else { format!("https://{}", c.site) };
                if !is_web(&c.site) {
                    return Err(Wrong::Link);
                }
            }
            c.phones.iter_mut().for_each(|p| *p = number(p));
            Record::new(MEDIA, b"text/vcard", vcard(&c).into_bytes())
        }
        Content::Wifi { name, .. } if name.is_empty() || name.len() > 32 || name.chars().any(char::is_control) => return Err(Wrong::WifiName),
        Content::Wifi { password: p, .. } if !p.is_empty() && !((8..=63).contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b))) => return Err(Wrong::WifiPassword),
        Content::Wifi { name, password, .. } => Record::new(MEDIA, b"application/vnd.wfa.wsc", wifi_payload(name, password)),
        Content::Phone { number: n } => {
            let n = number(n);
            if n.len() < 2 {
                return Err(Wrong::Phone);
            }
            link_record(&format!("tel:{n}"))
        }
        Content::Sms { number: n, text } => {
            let n = number(n);
            if n.len() < 2 {
                return Err(Wrong::Phone);
            }
            link_record(&if text.is_empty() { format!("sms:{n}") } else { format!("sms:{n}?body={}", percent_encoded(text)) })
        }
        Content::Mail { to, subject, text } => {
            if !is_mail(to) {
                return Err(Wrong::Mail);
            }
            link_record(&mail_link(to, subject, text))
        }
        Content::Place { lat, lon, name } => {
            let (Some(lat), Some(lon)) = (degrees(&lat.replace(',', "."), 90.0), degrees(&lon.replace(',', "."), 180.0)) else { return Err(Wrong::Place) };
            let name = name.replace(['(', ')'], " ");
            link_record(&if name.trim().is_empty() { format!("geo:{lat},{lon}") } else { format!("geo:{lat},{lon}?q={lat},{lon}({})", percent_encoded(name.trim())) })
        }
        Content::App { package } => Record::new(EXTERNAL, b"android.com:pkg", package.as_bytes().to_vec()),
        Content::Other { .. } => return Err(Wrong::Empty),
    })
}

fn is_mail(m: &str) -> bool {
    let m = m.trim();
    m.len() <= 254 && !m.chars().any(|c| c.is_whitespace() || is_hidden(c)) && m.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.') && !b.contains('@') && !b.starts_with('.') && !b.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back(c: Content) {
        let m = ndef::build(&[write(&c).unwrap()]);
        assert_eq!(of_message(&m), [c]);
    }

    #[test]
    fn what_a_person_writes_is_read_back() {
        there_and_back(Content::Link { url: "https://www.example.com/a?b=c#d".into(), title: String::new() });
        there_and_back(Content::Text { text: "Привіт\nсвіте 🙂".into() });
        there_and_back(Content::Wifi { name: "Моя мережа".into(), password: "good password".into(), kind: WifiKind::Personal });
        there_and_back(Content::Wifi { name: "Cafe".into(), password: String::new(), kind: WifiKind::Open });
        there_and_back(Content::Phone { number: "+380441234567".into() });
        there_and_back(Content::Sms { number: "+380441234567".into(), text: "так & ні".into() });
        there_and_back(Content::Mail { to: "a@b.example".into(), subject: "Тема?".into(), text: "1 + 1\n= 2".into() });
        there_and_back(Content::Place { lat: "50.4501".into(), lon: "-30.5234".into(), name: "Майдан, 1".into() });
        there_and_back(Content::Contact(Contact {
            name: "Леся; Українка".into(),
            phones: vec!["+380441234567".into()],
            mails: vec!["l@u.example".into()],
            company: "Поезія, Inc".into(),
            site: "https://u.example/".into(),
            address: "Київ, 1".into(),
        }));
    }

    #[test]
    fn only_web_links_are_links() {
        let of = |u: &str| of_link(u);
        for bad in ["javascript:alert(1)", "file:///etc/passwd", "intent://x#Intent;end", "https://", "http:///x", "ssh://host", "https://a b.example", "https://good.example\u{202e}moc", "--help", ""] {
            assert!(matches!(of(bad), Content::Other { .. }), "{bad}");
        }
        assert!(matches!(of("HTTPS://Example.com"), Content::Link { .. }));
        assert!(!is_web(&format!("https://a.example/{}", "x".repeat(MAX_LINK))));
        // file:// by its short code.
        assert!(matches!(of_record(&Record::new(WELL_KNOWN, b"U", b"\x1d/etc/passwd".to_vec())), Content::Other { .. }));
    }

    #[test]
    fn a_link_that_pretends_is_told() {
        assert_eq!(host("https://bank.example@evil.example:8080/x"), "evil.example:8080");
        assert!(is_odd("https://bank.example@evil.example/"));
        assert!(is_odd("https://xn--80ak6aa92e.com/") && is_odd("https://аpple.com/"));
        assert!(!is_odd("https://example.com/@me"));
    }

    #[test]
    fn a_poster_has_a_title() {
        let inside = ndef::build(&[link_record("http://a.example"), Record::new(WELL_KNOWN, b"T", b"\x02enHello\nthere".to_vec())]);
        assert_eq!(of_record(&Record::new(WELL_KNOWN, b"Sp", inside)), Content::Link { url: "http://a.example".into(), title: "Hello there".into() });
    }

    #[test]
    fn places_of_other_programs() {
        assert_eq!(of_link("geo:0,0?q=50.45,30.52(Kyiv+city)"), Content::Place { lat: "50.45".into(), lon: "30.52".into(), name: "Kyiv+city".into() });
        assert_eq!(of_link("geo:1.5,2,3;u=35"), Content::Place { lat: "1.5".into(), lon: "2".into(), name: String::new() });
        assert!(matches!(of_link("geo:95,2"), Content::Other { .. }));
        assert!(matches!(of_link("geo:inf,nan"), Content::Other { .. }));
    }

    #[test]
    fn text_of_other_programs() {
        assert_eq!(text(b"\x82en\x00H\x00i").as_deref(), Some("Hi"));
        assert_eq!(text(b"\x3fen"), None, "the language is longer than the record");
        assert_eq!(text(b""), None);
    }

    #[test]
    fn a_wifi_password_that_cannot_be_used() {
        let with = |auth: u16, key: &[u8]| {
            let at = |id: u16, v: &[u8]| [&id.to_be_bytes()[..], &(v.len() as u16).to_be_bytes(), v].concat();
            wifi(&at(CREDENTIAL, &[at(SSID, b"N"), at(AUTH, &auth.to_be_bytes()), at(KEY, key)].concat()))
        };
        let kind = |c: Option<Content>| match c {
            Some(Content::Wifi { kind, .. }) => kind,
            _ => panic!("no network"),
        };
        assert_eq!(kind(with(0x22, b"12345678")), WifiKind::Personal);
        assert_eq!(kind(with(0x20, b"short")), WifiKind::Unsupported);
        assert_eq!(kind(with(0x20, b"12345678\nnetwork={")), WifiKind::Unsupported);
        assert_eq!(kind(with(0x08, b"12345678")), WifiKind::Unsupported, "a network of a company");
        assert_eq!(kind(with(1, b"")), WifiKind::Open);
        assert!(wifi(&[0x10, 0x0e, 0xff, 0xff, 0]).is_none());
    }

    #[test]
    fn a_password_is_not_in_what_is_printed() {
        let c = Content::Wifi { name: "N".into(), password: "secret password".into(), kind: WifiKind::Personal };
        assert!(!format!("{c:?}").contains("secret"));
    }

    #[test]
    fn cards_of_other_phones() {
        let c = contact("BEGIN:VCARD\nVERSION:2.1\nN:Shevchenko;Taras;;;\nTEL;CELL:+38 (044) 123-45-67\nitem1.EMAIL;type=work:t@s.example\nURL:javascript:x\nNOTE:lo\n ng\nEND:VCARD").unwrap();
        assert_eq!((c.name.as_str(), c.phones[0].as_str(), c.mails[0].as_str(), c.site.as_str()), ("Taras Shevchenko", "+380441234567", "t@s.example", ""));
        assert!(contact("BEGIN:VCARD\nEND:VCARD").is_none());
        assert!(contact("Привіт усім тут").is_none());
        assert!(!vcard(&Contact { name: "a\r\nTEL:1".into(), ..Default::default() }).contains("\nTEL:1\r"));
    }

    #[test]
    fn what_a_person_wrote_wrong_is_told() {
        let w = |c| write(&c).unwrap_err();
        assert_eq!(w(Content::Link { url: "nothing".into(), title: String::new() }), Wrong::Link);
        assert_eq!(w(Content::Wifi { name: "N".into(), password: "short".into(), kind: WifiKind::Personal }), Wrong::WifiPassword);
        assert_eq!(w(Content::Mail { to: "a@b".into(), subject: String::new(), text: String::new() }), Wrong::Mail);
        assert_eq!(w(Content::Place { lat: "91".into(), lon: "0".into(), name: String::new() }), Wrong::Place);
        assert_eq!(write(&Content::Link { url: "example.com".into(), title: String::new() }).unwrap().payload, b"\x04example.com");
    }
}
