//! QR codes the camera is pointed at: what is in them and what one may do with it. Nothing is
//! done by itself: a code may hold anything.

use crate::mind::Small;

#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    /// A page of the web.
    Link(String),
    /// A wireless network to join.
    Wifi { name: String, password: String },
    Text(String),
}

impl Code {
    pub fn of(text: &str) -> Option<Self> {
        let t = text.trim();
        if t.is_empty() {
            return None;
        }
        let low = t.to_ascii_lowercase();
        if (low.starts_with("https://") || low.starts_with("http://")) && !t.contains(char::is_whitespace) && !t.contains(char::is_control) {
            return Some(Code::Link(t.into()));
        }
        if low.starts_with("wifi:") {
            if let Some(w) = wifi(&t[5..]) {
                return Some(w);
            }
        }
        Some(Code::Text(t.into()))
    }

    /// What it is, for a person: one line, no signs that turn or hide the text.
    pub fn shown(&self) -> String {
        let t = match self {
            Code::Link(t) | Code::Text(t) => t,
            Code::Wifi { name, .. } => name,
        };
        let odd = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
        t.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !odd(*c)).take(200).collect()
    }
}

/// `S:name;T:WPA;P:password;H:true;;` with `\` before signs that would end a part.
fn wifi(t: &str) -> Option<Code> {
    let (mut name, mut password) = (None, String::new());
    let mut part = String::new();
    let mut signs = t.chars();
    let mut end = |p: &mut String| {
        match p.split_once(':') {
            Some((k, v)) if k.eq_ignore_ascii_case("s") => name = Some(v.to_string()),
            Some((k, v)) if k.eq_ignore_ascii_case("p") => password = v.to_string(),
            _ => {}
        }
        p.clear();
    };
    while let Some(c) = signs.next() {
        match c {
            '\\' => part.extend(signs.next()),
            ';' => end(&mut part),
            c => part.push(c),
        }
    }
    end(&mut part);
    let name = name.filter(|n| !n.is_empty())?;
    Some(Code::Wifi { name, password })
}

/// The first code in a picture.
pub fn read(s: &Small) -> Option<Code> {
    let (w, h) = (s.w as usize, s.h as usize);
    let mut p = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let p = &s.px[(y * w + x) * 4..][..3];
        ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8
    });
    p.detect_grids().iter().find_map(|g| g.decode().ok()).and_then(|(_, t)| Code::of(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_says_what_it_is() {
        assert_eq!(Code::of(" https://favoros.pp.ua/a?b=1 "), Some(Code::Link("https://favoros.pp.ua/a?b=1".into())));
        assert_eq!(Code::of("HTTP://A.B"), Some(Code::Link("HTTP://A.B".into())));
        assert_eq!(Code::of("javascript:alert(1)"), Some(Code::Text("javascript:alert(1)".into())));
        assert_eq!(Code::of("https://a.b c"), Some(Code::Text("https://a.b c".into())));
        assert_eq!(Code::of("WIFI:T:WPA;S:My\\;net;P:a\\:b\\\\c;;"), Some(Code::Wifi { name: "My;net".into(), password: "a:b\\c".into() }));
        assert_eq!(Code::of("wifi:S:open;;"), Some(Code::Wifi { name: "open".into(), password: String::new() }));
        assert!(matches!(Code::of("WIFI:T:WPA;;"), Some(Code::Text(_))));
        assert_eq!(Code::of("  "), None);
        assert_eq!(Code::Text("a\u{202e}b\nc".into()).shown(), "ab c");
    }

    #[test]
    fn a_code_is_read_from_a_picture() {
        let t = "https://favoros.pp.ua";
        let q = qrcode::QrCode::new(t).unwrap();
        let n = q.width();
        let (w, h) = (400usize, 300usize);
        let mut px = vec![200u8; w * h * 4];
        let c = q.to_colors();
        for y in 0..n * 6 {
            for x in 0..n * 6 {
                let v = if c[y / 6 * n + x / 6] == qrcode::Color::Dark { 35 } else { 210 };
                let i = ((y + 50) * w + x + 90) * 4;
                px[i..i + 3].fill(v);
            }
        }
        let s = Small { px, w: w as u32, h: h as u32 };
        assert_eq!(read(&s), Some(Code::Link(t.into())));
        assert_eq!(read(&Small { px: vec![120; 64 * 64 * 4], w: 64, h: 64 }), None);
    }
}
