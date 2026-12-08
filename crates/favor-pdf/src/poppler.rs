//! PDF access through poppler-utils: `pdfinfo` (pages, sizes, title), `pdftocairo` (page
//! rasterisation) and `pdftotext -bbox-layout` (word boxes for search highlighting).

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DocInfo {
    pub title: String,
    /// Page sizes in points (rotation applied).
    pub pages: Vec<(f32, f32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    /// Box in points, origin top-left.
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

fn run(cmd: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().last().unwrap_or("error").trim().to_string());
    }
    Ok(out.stdout)
}

pub fn parse_info(text: &str) -> DocInfo {
    let mut info = DocInfo::default();
    let mut rot: Vec<i32> = Vec::new();
    for l in text.lines() {
        if let Some(t) = l.strip_prefix("Title:") {
            info.title = t.trim().to_string();
        } else if let Some(rest) = l.strip_prefix("Page ") {
            // "Page    1 size:  595 x 842 pts (A4)" / "Page    1 rot:   90"
            let rest = rest.trim_start();
            let Some((_, tail)) = rest.split_once(char::is_whitespace) else { continue };
            let tail = tail.trim_start();
            if let Some(sz) = tail.strip_prefix("size:") {
                let f: Vec<&str> = sz.split_whitespace().collect();
                if f.len() >= 3 {
                    if let (Ok(w), Ok(h)) = (f[0].parse::<f32>(), f[2].parse::<f32>()) {
                        info.pages.push((w, h));
                    }
                }
            } else if let Some(r) = tail.strip_prefix("rot:") {
                rot.push(r.trim().parse().unwrap_or(0));
            }
        }
    }
    for (i, r) in rot.iter().enumerate() {
        if (r.rem_euclid(180)) == 90 {
            if let Some(p) = info.pages.get_mut(i) {
                *p = (p.1, p.0);
            }
        }
    }
    if info.title == "()" {
        info.title.clear();
    }
    info
}

pub fn info(path: &Path) -> Result<DocInfo, String> {
    let p = path.to_string_lossy();
    let first = String::from_utf8_lossy(&run("pdfinfo", &[&p])?).into_owned();
    let n: usize = first
        .lines()
        .find_map(|l| l.strip_prefix("Pages:").and_then(|v| v.trim().parse().ok()))
        .ok_or("not a PDF document")?;
    let all = String::from_utf8_lossy(&run("pdfinfo", &["-f", "1", "-l", &n.max(1).to_string(), &p])?).into_owned();
    let mut info = parse_info(&all);
    if info.pages.is_empty() {
        info.pages = vec![(595.0, 842.0); n];
    }
    Ok(info)
}

/// Renders page `page` (1-based) at `dpi` and returns RGBA pixels.
pub fn render(path: &Path, page: usize, dpi: f32) -> Result<(u32, u32, Vec<u8>), String> {
    let pg = page.to_string();
    let png = run(
        "pdftocairo",
        &["-png", "-singlefile", "-r", &format!("{:.1}", dpi.clamp(8.0, 600.0)), "-f", &pg, "-l", &pg, &path.to_string_lossy(), "-"],
    )?;
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).map_err(|e| e.to_string())?.to_rgba8();
    Ok((img.width(), img.height(), img.into_raw()))
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

fn attr(tag: &str, name: &str) -> Option<f32> {
    let key = format!("{name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')?;
    tag[i..i + j].parse().ok()
}

pub fn parse_words(xhtml: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut rest = xhtml;
    while let Some(i) = rest.find("<word ") {
        rest = &rest[i..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[..gt];
        let Some(end) = rest[gt..].find("</word>") else { break };
        let text = unescape(&rest[gt + 1..gt + end]);
        if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (attr(tag, "xMin"), attr(tag, "yMin"), attr(tag, "xMax"), attr(tag, "yMax")) {
            out.push(Word { text, x0, y0, x1, y1 });
        }
        rest = &rest[gt + end..];
    }
    out
}

pub fn words(path: &Path, page: usize) -> Result<Vec<Word>, String> {
    let pg = page.to_string();
    let x = run("pdftotext", &["-bbox-layout", "-f", &pg, "-l", &pg, &path.to_string_lossy(), "-"])?;
    Ok(parse_words(&String::from_utf8_lossy(&x)))
}

/// Boxes (points) of every occurrence of `query` (case-insensitive; several words must follow
/// each other).
pub fn find(words: &[Word], query: &str) -> Vec<(f32, f32, f32, f32)> {
    let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let lower: Vec<String> = words.iter().map(|w| w.text.to_lowercase()).collect();
    let mut hits = Vec::new();
    'outer: for i in 0..words.len() {
        if i + terms.len() > words.len() {
            break;
        }
        for (k, t) in terms.iter().enumerate() {
            let w = &lower[i + k];
            let ok = if terms.len() == 1 {
                w.contains(t.as_str())
            } else if k == 0 {
                w.ends_with(t.as_str())
            } else if k == terms.len() - 1 {
                w.starts_with(t.as_str())
            } else {
                w == t
            };
            if !ok {
                continue 'outer;
            }
        }
        let span = &words[i..i + terms.len()];
        let x0 = span.iter().map(|w| w.x0).fold(f32::MAX, f32::min);
        let y0 = span.iter().map(|w| w.y0).fold(f32::MAX, f32::min);
        let x1 = span.iter().map(|w| w.x1).fold(f32::MIN, f32::max);
        let y1 = span.iter().map(|w| w.y1).fold(f32::MIN, f32::max);
        hits.push((x0, y0, x1, y1));
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_words_and_find() {
        let i = parse_info("Title:           Отчёт\nPages:           2\nPage    1 size:  595 x 842 pts (A4)\nPage    1 rot:   0\nPage    2 size:  595.3 x 841.9 pts (A4)\nPage    2 rot:   90\n");
        assert_eq!(i.title, "Отчёт");
        assert_eq!(i.pages, vec![(595.0, 842.0), (841.9, 595.3)]);
        let x = r#"<line><word xMin="10" yMin="20" xMax="40" yMax="30">Hello</word>
            <word xMin="45" yMin="20" xMax="80" yMax="30">wide</word><word xMin="85" yMin="20" xMax="120" yMax="30">world&amp;co</word></line>"#;
        let w = parse_words(x);
        assert_eq!(w.len(), 3);
        assert_eq!(w[2].text, "world&co");
        assert_eq!(find(&w, "ORL"), vec![(85.0, 20.0, 120.0, 30.0)]);
        assert_eq!(find(&w, "wide world"), vec![(45.0, 20.0, 120.0, 30.0)]);
        assert!(find(&w, "nothing").is_empty());
    }
}
