//! The registry of the Windows layer as Wine keeps it on disk (`system.reg`, `user.reg`): read only.

/// The data of a value, as far as anyone here needs it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Data {
    /// REG_SZ, REG_EXPAND_SZ, and REG_MULTI_SZ with a line break between the strings.
    Text(String),
    Dword(u32),
    /// Anything else, as written in the file.
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// `Software\Classes\.txt`, as the program wrote it.
    pub name: String,
    /// When it last changed: 100 ns since 1601, 0 when the file does not say.
    pub time: u64,
    /// The default value has an empty name.
    pub values: Vec<(String, Data)>,
}

impl Key {
    pub fn get(&self, name: &str) -> Option<&Data> {
        self.values.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, d)| d)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(Data::Text(t)) => Some(t),
            _ => None,
        }
    }
}

/// Reads up to the first `end` that is not escaped: the text and what follows.
fn escaped(s: &str, end: char) -> Option<(String, &str)> {
    let (mut out, mut it) = (Vec::<u16>::new(), s.char_indices().peekable());
    let push = |c: char, out: &mut Vec<u16>| out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    while let Some((i, c)) = it.next() {
        if c == end {
            return Some((String::from_utf16_lossy(&out), &s[i + c.len_utf8()..]));
        }
        if c != '\\' {
            push(c, &mut out);
            continue;
        }
        match it.next()?.1 {
            'n' => out.push(10),
            'r' => out.push(13),
            't' => out.push(9),
            'a' => out.push(7),
            'b' => out.push(8),
            'e' => out.push(27),
            'f' => out.push(12),
            'v' => out.push(11),
            'x' => {
                let mut v = 0u16;
                for _ in 0..4 {
                    let Some(d) = it.peek().and_then(|(_, c)| c.to_digit(16)) else { break };
                    v = v << 4 | d as u16;
                    it.next();
                }
                out.push(v);
            }
            c @ '0'..='7' => {
                let mut v = c.to_digit(8).unwrap_or(0) as u16;
                for _ in 0..2 {
                    let Some(d) = it.peek().and_then(|(_, c)| c.to_digit(8)) else { break };
                    v = v << 3 | d as u16;
                    it.next();
                }
                out.push(v);
            }
            c => push(c, &mut out),
        }
    }
    None
}

fn data(s: &str) -> Data {
    if let Some(t) = s.strip_prefix('"') {
        if let Some((t, _)) = escaped(t, '"') {
            return Data::Text(t);
        }
    }
    if let Some(d) = s.strip_prefix("dword:").and_then(|d| u32::from_str_radix(d.trim(), 16).ok()) {
        return Data::Dword(d);
    }
    if let Some((kind, t)) = s.strip_prefix("str(").and_then(|r| r.split_once("):\"")) {
        if let Some((t, _)) = escaped(t, '"') {
            // A list ends with an empty string.
            return Data::Text(if kind == "7" { t.trim_end_matches('\0').replace('\0', "\n") } else { t });
        }
    }
    Data::Other(s.to_string())
}

/// Every key for which `wanted` (it gets the name in small letters) says so.
pub fn parse(text: &str, wanted: &dyn Fn(&str) -> bool) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::new();
    let mut on = false;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix('[') {
            on = false;
            if let Some((name, _)) = escaped(rest, ']') {
                if wanted(&name.to_lowercase()) {
                    out.push(Key { name, time: 0, values: Vec::new() });
                    on = true;
                }
            }
            continue;
        }
        let Some(key) = out.last_mut().filter(|_| on) else { continue };
        if let Some(t) = line.strip_prefix("#time=") {
            key.time = u64::from_str_radix(t.trim(), 16).unwrap_or(0);
            continue;
        }
        let (name, rest) = if let Some(r) = line.strip_prefix("@=") {
            (String::new(), r)
        } else {
            let Some((name, r)) = line.strip_prefix('"').and_then(|r| escaped(r, '"')) else { continue };
            let Some(r) = r.strip_prefix('=') else { continue };
            (name, r)
        };
        // Long data goes on in the next line.
        let mut whole = rest.to_string();
        while !rest.starts_with(['"', 's']) && whole.ends_with('\\') {
            whole.pop();
            let Some(next) = lines.next() else { break };
            whole.push_str(next.trim_start());
        }
        key.values.push((name, data(&whole)));
    }
    out
}

/// The keys for which `wanted` (as in `parse`) says so, as a `.reg` file that puts them back.
/// `root`: `HKEY_LOCAL_MACHINE` for `system.reg`, `HKEY_CURRENT_USER` for `user.reg`. Without the
/// first line of such a file, so that parts can follow each other.
pub fn export(text: &str, root: &str, wanted: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::new();
    let mut on = false;
    let mut long = false;
    for line in text.lines() {
        if let (true, true) = (on, long) {
            out.push_str(&format!("{line}\r\n"));
            long = line.ends_with('\\');
            continue;
        }
        long = false;
        if let Some(rest) = line.strip_prefix('[') {
            on = false;
            if let Some((name, _)) = escaped(rest, ']').filter(|(n, _)| wanted(&n.to_lowercase())) {
                out.push_str(&format!("\r\n[{root}\\{name}]\r\n"));
                on = true;
            }
            continue;
        }
        if !on {
            continue;
        }
        let (name, rest) = if let Some(r) = line.strip_prefix("@=") {
            ("@".to_string(), r)
        } else {
            let Some((name, r)) = line.strip_prefix('"').and_then(|r| escaped(r, '"')) else { continue };
            let Some(r) = r.strip_prefix('=') else { continue };
            (quoted(&name), r)
        };
        let units = |t: &str, kind: &str| {
            let hex: Vec<String> = t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).map(|b| format!("{b:02x}")).collect();
            format!("hex({kind}):{}", hex.join(","))
        };
        let value = if let Some((t, _)) = rest.strip_prefix('"').and_then(|t| escaped(t, '"')) {
            if t.contains(|c: char| c.is_control()) { units(&t, "1") } else { quoted(&t) }
        } else if let Some((kind, t)) = rest.strip_prefix("str(").and_then(|r| r.split_once("):\"")) {
            let Some((t, _)) = escaped(t, '"') else { continue };
            units(&t, kind)
        } else {
            long = rest.ends_with('\\');
            rest.to_string()
        };
        out.push_str(&format!("{name}={value}\r\n"));
    }
    out
}

/// A string as a `.reg` file has it.
pub fn quoted(t: &str) -> String {
    format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_wine_writes() {
        let text = r#"WINE REGISTRY Version 2
;; All keys relative to REGISTRY\\Machine

#arch=win64

[Software\\Classes\\*\\shell\\\x0422\x0435st \[1\]] 1797621959
#time=1dd8f26f4a53136
@="\x041e\x0442\x043a\x0440\x044b\x0442\x044c \"%1\""
"Icon"=str(2):"%ProgramFiles%\\x\\y.exe,0"
"Long"=hex:01,02,\
  03,04
"n"=dword:0000001f
"l"=str(7):"a\0b\0"

[Other] 1
@="no"
"#;
        let keys = parse(text, &|k| k.starts_with("software\\classes\\"));
        assert_eq!(keys.len(), 1);
        let k = &keys[0];
        assert_eq!(k.name, "Software\\Classes\\*\\shell\\\u{422}\u{435}st [1]");
        assert_eq!(k.time, 0x1dd8f26f4a53136);
        assert_eq!(k.text(""), Some("Открыть \"%1\""));
        assert_eq!(k.text("icon"), Some("%ProgramFiles%\\x\\y.exe,0"));
        assert_eq!(k.get("Long"), Some(&Data::Other("hex:01,02,03,04".into())));
        assert_eq!(k.get("N"), Some(&Data::Dword(31)));
        assert_eq!(k.text("l"), Some("a\nb"));
    }

    #[test]
    fn writes_what_regedit_reads() {
        let text = "[Software\\\\A \\[1\\]] 1\n#time=1\n@=\"\\x0416 \\\"q\\\"\"\n\"p\"=str(2):\"%a%\\\\\"\n\"h\"=hex:01,\\\n  02\n\"d\"=dword:00000001\n[Software\\\\B] 1\n\"x\"=\"y\"\n";
        let got = export(text, "HKEY_CURRENT_USER", &|k| k == "software\\a [1]");
        assert_eq!(
            got,
            "\r\n[HKEY_CURRENT_USER\\Software\\A [1]]\r\n@=\"Ж \\\"q\\\"\"\r\n\"p\"=hex(2):25,00,61,00,25,00,5c,00,00,00\r\n\"h\"=hex:01,\\\r\n  02\r\n\"d\"=dword:00000001\r\n"
        );
    }
}
