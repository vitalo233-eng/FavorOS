//! What a tag says, in words for the window and for the terminal.

use favor_config::i18n::pick;
use favor_config::tr;
use favor_nfcore::content::{self, Content, WifiKind};
use favor_nfcore::{ndef, Kind, Tag};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub kind: &'static str,
    pub title: String,
    pub line: String,
    pub warning: String,
    pub action: String,
    pub copy: String,
    /// What is copied is a password.
    pub secret: bool,
}

pub fn kind(c: &Content) -> &'static str {
    match c {
        Content::Link { .. } => "link",
        Content::Text { .. } => "text",
        Content::Contact(_) => "contact",
        Content::Wifi { .. } => "wifi",
        Content::Phone { .. } => "phone",
        Content::Sms { .. } => "sms",
        Content::Mail { .. } => "mail",
        Content::Place { .. } => "place",
        Content::App { .. } => "app",
        Content::Other { .. } => "other",
    }
}

/// One line that says what it is about.
pub fn title(c: &Content) -> String {
    match c {
        Content::Link { title, url } if title.is_empty() => content::host(url).to_string(),
        Content::Link { title, .. } => title.clone(),
        Content::Text { text } => content::line(text, 120),
        Content::Contact(c) => c.name.clone(),
        Content::Wifi { name, .. } => name.clone(),
        Content::Phone { number } | Content::Sms { number, .. } => number.clone(),
        Content::Mail { to, .. } => to.clone(),
        Content::Place { name, lat, lon } if name.is_empty() => format!("{lat}, {lon}"),
        Content::Place { name, .. } => name.clone(),
        Content::App { package } => package.clone(),
        Content::Other { what, .. } => what.clone(),
    }
}

pub fn row(c: &Content) -> Row {
    let join = |v: &[&str]| v.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n");
    let base = Row { kind: kind(c), title: title(c), ..Row::default() };
    match c {
        Content::Link { url, .. } => Row {
            line: url.clone(),
            warning: if content::is_odd(url) {
                tr!(
                    "Адрес выглядит необычно. На самом деле ссылка ведёт на {}",
                    "The address looks unusual. The link really leads to {}",
                    "Адреса виглядає незвично. Насправді посилання веде на {}",
                    content::host(url)
                )
            } else {
                String::new()
            },
            action: pick("Открыть", "Open", "Відкрити").into(),
            copy: url.clone(),
            ..base
        },
        Content::Text { text } => Row { title: text.clone(), copy: text.clone(), ..base },
        Content::Contact(p) => {
            let (phones, mails) = (p.phones.join(", "), p.mails.join(", "));
            Row {
                line: join(&[&p.company, &phones, &mails, &p.site, &p.address]),
                action: pick("Сохранить", "Save", "Зберегти").into(),
                copy: join(&[&p.name, &p.company, &phones, &mails, &p.site, &p.address]),
                ..base
            }
        }
        Content::Wifi { kind: WifiKind::Personal, password, .. } if password.is_empty() => {
            Row { line: pick("Пароль здесь не хранится. Поднесите метку ещё раз.", "The password is not kept here. Hold the tag again.", "Пароль тут не зберігається. Піднесіть мітку ще раз.").into(), ..base }
        }
        Content::Wifi { kind, password, .. } => Row {
            line: match kind {
                WifiKind::Personal => pick("С паролем. Скопировать можно только пароль.", "With a password. Only the password is copied.", "З паролем. Скопіювати можна лише пароль."),
                WifiKind::Open => pick("Открытая сеть, без пароля", "An open network without a password", "Відкрита мережа, без пароля"),
                WifiKind::Unsupported => pick("К такой сети с метки подключиться нельзя.", "Such a network cannot be joined from a tag.", "До такої мережі з мітки підключитися не можна."),
            }
            .into(),
            warning: if *kind == WifiKind::Open {
                pick("В открытой сети ваши данные могут видеть посторонние.", "In an open network strangers may see your data.", "У відкритій мережі ваші дані можуть бачити сторонні.").into()
            } else {
                String::new()
            },
            action: if *kind == WifiKind::Unsupported { String::new() } else { pick("Подключиться", "Connect", "Підключитися").into() },
            copy: password.clone(),
            secret: true,
            ..base
        },
        Content::Phone { number } => Row { copy: number.clone(), ..base },
        Content::Sms { number, text } => Row { line: text.clone(), copy: join(&[number, text]), ..base },
        Content::Mail { to, subject, text } => Row { line: join(&[subject, text]), action: pick("Написать", "Write", "Написати").into(), copy: to.clone(), ..base },
        Content::Place { lat, lon, .. } => Row { line: format!("{lat}, {lon}"), action: pick("На карте", "On the map", "На мапі").into(), copy: format!("{lat}, {lon}"), ..base },
        Content::App { package } => Row { action: "Google Play".into(), copy: package.clone(), ..base },
        Content::Other { size, .. } => Row { line: tr!("{} байт", "{} bytes", "{} байтів", size), ..base },
    }
}

/// The bytes of every record, sixteen in a row; the password of a network is left out.
pub fn raw(message: &[u8]) -> Vec<String> {
    let of = |r: &ndef::Record| {
        let mut p = r.payload.clone();
        if let [Content::Wifi { password, .. }] = &content::read(std::slice::from_ref(r))[..] {
            let n = password.len();
            if n > 0 {
                while let Some(at) = p.windows(n).position(|w| w == password.as_bytes()) {
                    p[at..at + n].fill(0);
                }
            }
        }
        let mut out = format!("TNF {} · {} · {}", r.format, content::line(&String::from_utf8_lossy(&r.kind), 80), p.len());
        for row in p.chunks(8).take(256) {
            let hex: String = row.iter().map(|b| format!("{b:02x} ")).collect();
            let text: String = row.iter().map(|b| if (0x20..0x7f).contains(b) { char::from(*b) } else { '·' }).collect();
            out.push_str(&format!("\n{hex:<24} {text}"));
        }
        out
    };
    ndef::parse(message).map(|r| r.iter().map(of).collect()).unwrap_or_default()
}

pub fn tag_title(t: &Tag) -> &'static str {
    match t.kind {
        Kind::Card => pick("Карта", "Card", "Картка"),
        _ if t.broken => pick("Метка с повреждёнными данными", "A tag with damaged data", "Мітка з пошкодженими даними"),
        _ if t.is_empty() => pick("Пустая метка", "An empty tag", "Порожня мітка"),
        _ => pick("Метка", "Tag", "Мітка"),
    }
}

pub fn tag_line(t: &Tag) -> &'static str {
    match t.kind {
        Kind::Type2 => pick("Тип 2 · NTAG, Ultralight", "Type 2 · NTAG, Ultralight", "Тип 2 · NTAG, Ultralight"),
        Kind::Type4 => pick("Тип 4 · ISO-DEP", "Type 4 · ISO-DEP", "Тип 4 · ISO-DEP"),
        Kind::Type5 => pick("Тип 5 · ISO 15693", "Type 5 · ISO 15693", "Тип 5 · ISO 15693"),
        Kind::Card => pick(
            "Банковская, проездная, пропуск или телефон. Такие карты система не читает.",
            "A bank card, a travel card, a pass or a phone. The system does not read such cards.",
            "Банківська, проїзна, перепустка або телефон. Такі картки система не читає.",
        ),
    }
}

/// How large a message is and what it fits on.
pub fn size(bytes: usize) -> String {
    match bytes {
        0..=137 => tr!("{} байт, поместится на любую метку", "{} bytes, fits on any tag", "{} байтів, вміститься на будь-яку мітку", bytes),
        138..=492 => tr!("{} байт, нужна метка NTAG215 или больше", "{} bytes, needs an NTAG215 tag or larger", "{} байтів, потрібна мітка NTAG215 або більша", bytes),
        493..=868 => tr!("{} байт, нужна метка NTAG216 или больше", "{} bytes, needs an NTAG216 tag or larger", "{} байтів, потрібна мітка NTAG216 або більша", bytes),
        _ => tr!("{} байт, на обычную метку не поместится", "{} bytes, too much for a common tag", "{} байтів, на звичайну мітку не вміститься", bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_is_not_among_the_bytes() {
        let c = Content::Wifi { name: "Home".into(), password: "secret password".into(), kind: WifiKind::Personal };
        let m = ndef::build(&[content::write(&c).unwrap()]);
        // The rows are cut anywhere: the bytes are put together again first.
        let bytes: Vec<u8> = raw(&m)
            .concat()
            .lines()
            .skip(1)
            .flat_map(|l| l[..24].split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect::<Vec<_>>())
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("Home") && !text.contains("secret") && !text.contains("password"), "{text}");
        let r = row(&c);
        assert!(r.secret && !r.title.contains("secret") && !r.line.contains("secret"));
    }

    #[test]
    fn a_link_that_pretends_is_warned_about() {
        let of = |u: &str| row(&Content::Link { url: u.into(), title: "My bank".into() });
        assert!(of("https://bank.example@evil.example/").warning.contains("evil.example"));
        assert!(of("https://bank.example/").warning.is_empty());
        assert_eq!(of("https://bank.example/").line, "https://bank.example/");
    }
}
