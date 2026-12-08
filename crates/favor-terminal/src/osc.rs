//! OSC 7 (working directory), OSC 8 (hyperlinks), and plain URL detection.

use std::path::PathBuf;

/// Maximum bytes buffered for a single OSC 7 payload.
const MAX_OSC_PAYLOAD: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Ground,
    Esc,
    OscCode,
    Osc7Body,
    Osc7Esc,
}

/// Incremental byte-stream scanner that extracts OSC 7 (`ESC ] 7 ; <uri> BEL|ST`)
/// working directory notifications from raw PTY output without interfering with VTE parsing.
#[derive(Debug)]
pub struct Osc7Tracker {
    state: ScanState,
    code_buf: [u8; 8],
    code_len: usize,
    body: Vec<u8>,
}

impl Default for Osc7Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc7Tracker {
    pub fn new() -> Self {
        Self {
            state: ScanState::Ground,
            code_buf: [0; 8],
            code_len: 0,
            body: Vec::new(),
        }
    }

    /// Scans `bytes` and returns the most recent valid working directory reported via OSC 7.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<PathBuf> {
        let mut latest: Option<PathBuf> = None;
        let mut i = 0;
        while i < bytes.len() {
            // Fast path: skip straight to the next ESC when in Ground state.
            if self.state == ScanState::Ground {
                if let Some(rel) = bytes[i..].iter().position(|&b| b == 0x1b) {
                    i += rel + 1;
                    self.state = ScanState::Esc;
                    continue;
                }
                break;
            }

            let b = bytes[i];
            i += 1;
            match self.state {
                ScanState::Ground => unreachable!(),
                ScanState::Esc => {
                    if b == b']' {
                        self.code_len = 0;
                        self.state = ScanState::OscCode;
                    } else if b != 0x1b {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::OscCode => {
                    if b == b';' {
                        if &self.code_buf[..self.code_len] == b"7" {
                            self.body.clear();
                            self.state = ScanState::Osc7Body;
                        } else {
                            self.state = ScanState::Ground;
                        }
                    } else if b.is_ascii_digit() && self.code_len < self.code_buf.len() {
                        self.code_buf[self.code_len] = b;
                        self.code_len += 1;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::Osc7Body => {
                    if b == 0x07 {
                        if let Ok(s) = std::str::from_utf8(&self.body) {
                            if let Some(p) = parse_osc7_uri(s) {
                                latest = Some(p);
                            }
                        }
                        self.body.clear();
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        self.state = ScanState::Osc7Esc;
                    } else if self.body.len() < MAX_OSC_PAYLOAD {
                        self.body.push(b);
                    } else {
                        self.body.clear();
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::Osc7Esc => {
                    if b == b'\\' {
                        if let Ok(s) = std::str::from_utf8(&self.body) {
                            if let Some(p) = parse_osc7_uri(s) {
                                latest = Some(p);
                            }
                        }
                        self.body.clear();
                        self.state = ScanState::Ground;
                    } else if b == b']' {
                        self.body.clear();
                        self.code_len = 0;
                        self.state = ScanState::OscCode;
                    } else {
                        self.body.clear();
                        self.state = ScanState::Ground;
                    }
                }
            }
        }
        latest
    }
}

/// Parses an OSC 7 `file://[host]/path` URI into a local filesystem path.
pub fn parse_osc7_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let (host, raw_path) = (&rest[..slash], &rest[slash..]);

    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        if let Some(local) = local_hostname() {
            if !host.eq_ignore_ascii_case(&local) {
                return None;
            }
        }
    }

    let decoded = percent_decode(raw_path)?;
    if decoded.is_empty() || !decoded.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `gethostname` writes a NUL-terminated string up to `buf.len()` bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end]).ok().map(String::from)
}

/// Decodes `%XX` byte escapes into UTF-8.
pub fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parsed OSC 8 hyperlink payload (also tested independently alongside `vte`'s built-in OSC 8).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Osc8Hyperlink {
    Open { id: Option<String>, uri: String },
    Close,
}

/// Parses an OSC 8 payload of the form `params;uri` (after `ESC ] 8 ;`).
#[allow(dead_code)]
pub fn parse_osc8_payload(payload: &str) -> Option<Osc8Hyperlink> {
    let (params, uri) = payload.split_once(';')?;
    if uri.is_empty() {
        return Some(Osc8Hyperlink::Close);
    }
    let id = params
        .split(':')
        .find_map(|kv| kv.strip_prefix("id="))
        .filter(|v| !v.is_empty())
        .map(String::from);
    Some(Osc8Hyperlink::Open {
        id,
        uri: uri.to_string(),
    })
}

/// Detects a plain URL (`http://`, `https://`, `file://`, `ftp://`) on `line` covering `col`.
/// Returns `(start_col, end_col_inclusive, url)`.
pub fn detect_url_at(line: &[char], col: usize) -> Option<(usize, usize, String)> {
    if col >= line.len() || line[col].is_whitespace() {
        return None;
    }
    // Expand around `col` to whitespace or hard delimiters.
    let is_delim = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`');
    if is_delim(line[col]) {
        return None;
    }
    let mut start = col;
    while start > 0 && !is_delim(line[start - 1]) {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < line.len() && !is_delim(line[end + 1]) {
        end += 1;
    }

    let token: String = line[start..=end].iter().collect();
    // Locate scheme inside token (handles cases like `(https://example.com)`).
    let schemes = ["https://", "http://", "file://", "ftp://"];
    let scheme_byte = schemes.iter().filter_map(|s| token.find(s)).min()?;
    let prefix_chars = token[..scheme_byte].chars().count();
    let url_start = start + prefix_chars;
    if col < url_start {
        return None;
    }

    let mut url_end = end;
    // Strip trailing sentence punctuation and unbalanced closing brackets.
    while url_end >= url_start {
        let ch = line[url_end];
        let drop = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let slice = &line[url_start..=url_end];
                slice.iter().filter(|&&c| c == ')').count()
                    > slice.iter().filter(|&&c| c == '(').count()
            }
            ']' => {
                let slice = &line[url_start..=url_end];
                slice.iter().filter(|&&c| c == ']').count()
                    > slice.iter().filter(|&&c| c == '[').count()
            }
            '}' => {
                let slice = &line[url_start..=url_end];
                slice.iter().filter(|&&c| c == '}').count()
                    > slice.iter().filter(|&&c| c == '{').count()
            }
            _ => false,
        };
        if drop {
            if url_end == 0 {
                break;
            }
            url_end -= 1;
        } else {
            break;
        }
    }

    if col > url_end || url_end <= url_start + 7 {
        return None;
    }
    let url: String = line[url_start..=url_end].iter().collect();
    Some((url_start, url_end, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7_parses_bel_st_chunked_and_percent_encoded() {
        assert_eq!(
            parse_osc7_uri("file://localhost/home/user/My%20Docs/%D0%A2%D0%B5%D1%81%D1%82"),
            Some(PathBuf::from("/home/user/My Docs/Тест"))
        );
        assert_eq!(
            parse_osc7_uri("file:///var/lib/favoros"),
            Some(PathBuf::from("/var/lib/favoros"))
        );
        assert_eq!(parse_osc7_uri("http://example.com/a"), None);

        let mut tracker = Osc7Tracker::new();
        assert_eq!(tracker.feed(b"hello \x1b]7;file://local"), None);
        assert_eq!(
            tracker.feed(b"host/tmp/work\x1b\\world"),
            Some(PathBuf::from("/tmp/work"))
        );
        assert_eq!(
            tracker.feed(b"\x1b]7;file:///etc\x07"),
            Some(PathBuf::from("/etc"))
        );
    }

    #[test]
    fn osc8_parses_open_and_close() {
        assert_eq!(
            parse_osc8_payload("id=link42:foo=bar;https://example.com/a;b"),
            Some(Osc8Hyperlink::Open {
                id: Some("link42".into()),
                uri: "https://example.com/a;b".into(),
            })
        );
        assert_eq!(
            parse_osc8_payload(";https://favor.os"),
            Some(Osc8Hyperlink::Open {
                id: None,
                uri: "https://favor.os".into(),
            })
        );
        assert_eq!(parse_osc8_payload(";"), Some(Osc8Hyperlink::Close));
    }

    #[test]
    fn plain_url_detection_handles_punctuation() {
        let chars: Vec<char> = "See (https://example.com/foo(bar)).".chars().collect();
        let (s, e, url) = detect_url_at(&chars, 10).unwrap();
        assert_eq!(url, "https://example.com/foo(bar)");
        assert_eq!(s, 5);
        assert_eq!(e, 32);
        assert!(detect_url_at(&chars, 1).is_none());
    }
}
