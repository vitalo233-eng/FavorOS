//! The people of one person: `contacts.vcf` in their home, a vCard file as every phone writes and
//! reads it. What is not understood here is kept as it is.

use std::path::{Path, PathBuf};

use crate::number;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contact {
    /// Its UID.
    pub id: String,
    pub name: String,
    pub phones: Vec<Phone>,
    pub mails: Vec<String>,
    pub note: String,
    pub starred: bool,
    /// Lines that mean nothing here.
    pub rest: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Mobile,
    Home,
    Work,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Phone {
    pub number: String,
    pub kind: Kind,
}

pub fn file(home: &Path) -> PathBuf {
    home.join(".local/share/favoros/contacts.vcf")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut c = s.chars();
    while let Some(x) = c.next() {
        match x {
            '\\' => match c.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            },
            x => out.push(x),
        }
    }
    out
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\\' | ',' | ';' => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out
}

/// Parts between bare semicolons.
fn parts(s: &str) -> Vec<String> {
    let (mut out, mut now, mut quoted) = (Vec::new(), String::new(), false);
    for c in s.chars() {
        match c {
            ';' if !quoted => out.push(std::mem::take(&mut now)),
            c => now.push(c),
        }
        quoted = c == '\\' && !quoted;
    }
    out.push(now);
    out.iter().map(|p| unescape(p)).collect()
}

fn quoted_printable(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'=').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(x) => {
                out.push(x);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lines as they were before they were folded.
fn unfolded(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in text.lines() {
        let l = l.trim_end_matches('\r');
        let soft = out.last().is_some_and(|p| p.to_ascii_uppercase().contains("QUOTED-PRINTABLE") && p.ends_with('='));
        match out.last_mut() {
            Some(p) if soft => {
                p.pop();
                p.push_str(l);
            }
            Some(p) if l.starts_with([' ', '\t']) => p.push_str(&l[1..]),
            _ => out.push(l.to_string()),
        }
    }
    out
}

pub fn parse(text: &str) -> Vec<Contact> {
    let mut all = Vec::new();
    let mut now: Option<Contact> = None;
    for line in unfolded(text) {
        let Some((head, value)) = line.split_once(':') else { continue };
        let upper = head.to_ascii_uppercase();
        let mut words = upper.split(';');
        // `item1.TEL`: the group says nothing here.
        let name = words.next().unwrap_or_default().rsplit('.').next().unwrap_or_default().to_string();
        let given: Vec<&str> = words.collect();
        let value = if upper.contains("QUOTED-PRINTABLE") { quoted_printable(value) } else { value.to_string() };
        match (name.as_str(), &mut now) {
            ("BEGIN", _) => now = Some(Contact::default()),
            ("END", _) => {
                let Some(mut c) = now.take() else { continue };
                if c.name.is_empty() {
                    c.name = c.phones.first().map(|p| p.number.clone()).or_else(|| c.mails.first().cloned()).unwrap_or_default();
                }
                // Made of the whole name when it was written: made again then.
                let made = parted(&c.name);
                c.rest.retain(|r| *r != made);
                if !c.name.is_empty() {
                    all.push(c);
                }
            }
            (_, None) => {}
            ("VERSION", _) => {}
            ("UID", Some(c)) => c.id = unescape(&value),
            ("FN", Some(c)) => c.name = unescape(&value).trim().to_string(),
            ("N", Some(c)) => {
                if c.name.is_empty() {
                    let p = parts(&value);
                    let get = |i: usize| p.get(i).map(String::as_str).unwrap_or_default().trim().to_string();
                    c.name = [get(3), get(1), get(2), get(0), get(4)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                }
                c.rest.push(line);
            }
            ("TEL", Some(c)) => {
                let number = unescape(&value);
                let number = number.strip_prefix("tel:").unwrap_or(&number).trim().to_string();
                let of = |k: &str| given.iter().any(|g| g.trim_start_matches("TYPE=").split(',').any(|t| t.trim_matches('"') == k));
                let kind = if of("CELL") || of("MOBILE") {
                    Kind::Mobile
                } else if of("WORK") {
                    Kind::Work
                } else if of("HOME") {
                    Kind::Home
                } else if given.is_empty() {
                    Kind::Mobile
                } else {
                    Kind::Other
                };
                if !number.is_empty() && !c.phones.iter().any(|p| p.number == number) {
                    c.phones.push(Phone { number, kind });
                }
            }
            ("EMAIL", Some(c)) => c.mails.push(unescape(&value)),
            ("NOTE", Some(c)) => c.note = unescape(&value),
            ("X-FAVOROS-STARRED", Some(c)) => c.starred = value.trim() == "1",
            (_, Some(c)) => c.rest.push(line),
        }
    }
    all
}

/// Version 3 wants the parts of the name; the last word is taken for the family.
fn parted(name: &str) -> String {
    let (given, family) = name.rsplit_once(' ').unwrap_or((name, ""));
    format!("N:{};{};;;", escape(family), escape(given))
}

fn is_parted(line: &str) -> bool {
    line.get(..2).is_some_and(|h| matches!(h, "N:" | "N;" | "n:" | "n;"))
}

/// At most 75 bytes a line, never in the middle of a letter.
fn folded(line: &str, out: &mut String) {
    let mut room = 75;
    for c in line.chars() {
        if c.len_utf8() > room {
            out.push_str("\r\n ");
            room = 74;
        }
        out.push(c);
        room -= c.len_utf8();
    }
    out.push_str("\r\n");
}

pub fn write(all: &[Contact]) -> String {
    let mut out = String::new();
    for c in all {
        let mut line = |l: String| folded(&l, &mut out);
        line("BEGIN:VCARD".into());
        line("VERSION:3.0".into());
        line(format!("UID:{}", escape(&c.id)));
        line(format!("FN:{}", escape(&c.name)));
        if !c.rest.iter().any(|r| is_parted(r)) {
            line(parted(&c.name));
        }
        for p in &c.phones {
            let kind = match p.kind {
                Kind::Mobile => "CELL",
                Kind::Home => "HOME",
                Kind::Work => "WORK",
                Kind::Other => "VOICE",
            };
            line(format!("TEL;TYPE={kind}:{}", escape(&p.number)));
        }
        c.mails.iter().for_each(|m| line(format!("EMAIL:{}", escape(m))));
        if !c.note.is_empty() {
            line(format!("NOTE:{}", escape(&c.note)));
        }
        if c.starred {
            line("X-FAVOROS-STARRED:1".into());
        }
        c.rest.iter().for_each(|r| line(r.clone()));
        line("END:VCARD".into());
    }
    out
}

fn new_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/uuid").map(|s| s.trim().to_string()).unwrap_or_default()
}

/// The people, by name.
#[derive(Debug, Clone, Default)]
pub struct Book {
    pub all: Vec<Contact>,
}

impl Book {
    pub fn load(file: &Path) -> Self {
        let mut b = Self { all: parse(&std::fs::read_to_string(file).unwrap_or_default()) };
        b.order();
        b
    }

    fn order(&mut self) {
        for c in &mut self.all {
            if c.id.is_empty() {
                c.id = new_id();
            }
        }
        self.all.sort_by_cached_key(|c| c.name.to_lowercase());
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        favor_sys::private_file::write(file, write(&self.all).as_bytes())
    }

    /// Whose number it is.
    pub fn of(&self, number: &str) -> Option<&Contact> {
        if number.is_empty() {
            return None;
        }
        self.all.iter().find(|c| c.phones.iter().any(|p| number::same(&p.number.chars().filter(|c| !" -().".contains(*c)).collect::<String>(), number)))
    }

    /// Puts it in the place of the one with the same id, or as a new one.
    pub fn put(&mut self, mut c: Contact) {
        match self.all.iter_mut().find(|o| !c.id.is_empty() && o.id == c.id) {
            Some(o) => {
                if o.name != c.name {
                    c.rest.retain(|r| !is_parted(r));
                }
                *o = c;
            }
            None => self.all.push(c),
        }
        self.order();
    }

    pub fn remove(&mut self, id: &str) {
        self.all.retain(|c| c.id != id);
    }

    /// Takes the people of another file; those that are here already with the same name and numbers
    /// are passed over. Returns how many came.
    pub fn take(&mut self, text: &str) -> usize {
        let before = self.all.len();
        for mut c in parse(text) {
            let known = self.all.iter().any(|o| o.name == c.name && c.phones.iter().all(|p| o.phones.iter().any(|q| number::same(&q.number, &p.number))));
            if known {
                continue;
            }
            if self.all.iter().any(|o| o.id == c.id) {
                c.id.clear();
            }
            self.all.push(c);
        }
        self.order();
        self.all.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "BEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=D0=86;=D0=9E=D0=BB=D1=8F;;;\r\nTEL;CELL;PREF:+380 44 000-00-01\r\nTEL;WORK:0440000002\r\nPHOTO;ENCODING=BASE64;JPEG:AAAA\r\n BBBB\r\n\r\nEND:VCARD\r\n";
    const NEW: &str = "BEGIN:VCARD\nVERSION:4.0\nUID:u1\nFN:Smith\\, Ann\nitem1.TEL;TYPE=\"work,voice\";VALUE=uri:tel:+380440000003\nEMAIL:ann@example.org\nNOTE:one\\ntwo\nORG:Example\nEND:VCARD\n";

    #[test]
    fn cards_of_other_phones_are_read() {
        let a = parse(OLD);
        assert_eq!((a[0].name.as_str(), a[0].phones.len()), ("Оля І", 2));
        assert_eq!((a[0].phones[0].kind, a[0].phones[1].kind), (Kind::Mobile, Kind::Work));
        let b = parse(NEW);
        assert_eq!((b[0].name.as_str(), b[0].note.as_str(), b[0].id.as_str()), ("Smith, Ann", "one\ntwo", "u1"));
        assert_eq!(b[0].phones, [Phone { number: "+380440000003".into(), kind: Kind::Work }]);
        assert!(parse("nonsense\nBEGIN:VCARD\nEND:VCARD").is_empty());
    }

    #[test]
    fn nothing_is_lost_on_the_way() {
        let mut b = Book::default();
        assert_eq!((b.take(OLD), b.take(NEW), b.take(NEW)), (1, 1, 0));
        b.all[0].starred = true;
        b.all[0].note = "дуже довга нотатка, яка не вміщується в один рядок файлу і тому згортається; ось так".into();
        let d = tempfile::tempdir().unwrap();
        let f = file(d.path());
        b.save(&f).unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("ORG:Example") && text.contains("BBBB") && text.lines().all(|l| l.len() <= 75));
        assert_eq!(Book::load(&f).all, b.all);
    }

    #[test]
    fn a_caller_is_known_with_and_without_the_country() {
        let mut b = Book::default();
        b.take(OLD);
        assert!(b.of("0440000001").is_some() && b.of("+380440000002").is_some());
        assert!(b.of("+380440000009").is_none() && b.of("").is_none());
        let id = b.all[0].id.clone();
        let mut c = b.all[0].clone();
        c.name = "Olha".into();
        b.put(c);
        assert_eq!((b.all.len(), b.all[0].name.as_str()), (1, "Olha"));
        b.remove(&id);
        assert!(b.all.is_empty());
    }
}
