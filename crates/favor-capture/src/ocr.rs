//! Text from a picture, read by `tesseract` on this computer. Without it nothing is offered.

use favor_config::tr;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub fn program() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join("tesseract")).find(|p| p.is_file())
}

/// Languages to read: that of the interface and English, of those that are there.
pub fn languages(listed: &str, interface: &str) -> String {
    let have: Vec<&str> = listed.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains(' ')).collect();
    let own = match interface {
        "ru" => "rus",
        "uk" => "ukr",
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "pl" => "pol",
        "pt" => "por",
        "cs" => "ces",
        "tr" => "tur",
        "ja" => "jpn",
        "ko" => "kor",
        _ => "eng",
    };
    let mut v = Vec::new();
    for l in [own, "eng"] {
        if have.contains(&l) && !v.contains(&l) {
            v.push(l);
        }
    }
    v.join("+")
}

/// Waits for the program: call it from a thread.
pub fn read(png: Vec<u8>, interface: &str) -> Result<String, String> {
    let failed = |e: String| tr!("Текст не прочитан: {}", "The text was not read: {}", "Текст не прочитано: {}", e);
    let prog = program().ok_or_else(|| failed("tesseract".into()))?;
    let list = Command::new(&prog).arg("--list-langs").output().map_err(|e| failed(e.to_string()))?;
    let langs = languages(&String::from_utf8_lossy(&list.stdout), interface);
    let mut c = Command::new(&prog);
    c.args(["stdin", "stdout"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if !langs.is_empty() {
        c.args(["-l", &langs]);
    }
    let mut child = c.spawn().map_err(|e| failed(e.to_string()))?;
    let mut stdin = child.stdin.take();
    let feed = std::thread::spawn(move || stdin.take().map(|mut s| s.write_all(&png)));
    let out = child.wait_with_output().map_err(|e| failed(e.to_string()))?;
    let _ = feed.join();
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(failed(said.lines().last().unwrap_or("").to_string()));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() { Err(tr!("Текста на картинке не видно.", "No text is seen in the picture.", "Тексту на картинці не видно.")) } else { Ok(text) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_languages_that_are_there() {
        let l = "List of available languages (3):\neng\nosd\nrus\n";
        assert_eq!(super::languages(l, "ru"), "rus+eng");
        assert_eq!(super::languages(l, "uk"), "eng");
        assert_eq!(super::languages(l, "en"), "eng");
        assert_eq!(super::languages("", "ru"), "");
    }
}
