//! Screen reader voice (Settings → Accessibility → Read aloud): espeak-ng rendered to WAV and
//! played through PipeWire. A new phrase interrupts the one being spoken.

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

static CURRENT: Mutex<Option<Child>> = Mutex::new(None);

/// espeak-ng voice for a FavorOS UI language.
pub fn voice_for(lang: &str) -> &'static str {
    let code = favor_config::i18n::language(lang).code;
    match code {
        "ru" => "ru",
        "uk" => "uk",
        "pt_BR" => "pt-br",
        "pt" => "pt",
        "zh_CN" | "zh_TW" => "cmn",
        "nb" => "nb",
        "en" => "en-us",
        // espeak-ng names the other languages by their ISO 639-1 codes.
        _ => code,
    }
}

pub fn available() -> bool {
    std::path::Path::new("/usr/bin/espeak-ng").exists()
}

/// Strips control characters and markup-ish noise and limits the length of a phrase.
pub fn clean(text: &str) -> String {
    let t: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t.chars().take(300).collect()
}

pub fn stop() {
    if let Ok(mut cur) = CURRENT.lock() {
        if let Some(mut child) = cur.take() {
            // The pipeline runs in its own process group: stop espeak and pw-play together.
            // SAFETY: kill(2) on the process group of a child we spawned.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
            let _ = child.wait();
        }
    }
}

pub fn speak(text: &str, lang: &str) {
    let text = clean(text);
    if text.is_empty() || !available() {
        return;
    }
    stop();
    let mut cmd = Command::new("/bin/sh");
    // The phrase is passed as $1, never interpolated into the script.
    cmd.args(["-c", "espeak-ng -v \"$2\" -s 170 --stdout -- \"$1\" | pw-play --properties='{\"node.name\":\"favor-speech\"}' -", "favor-speech", &text, voice_for(lang)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if let Ok(child) = cmd.spawn() {
        if let Ok(mut cur) = CURRENT.lock() {
            *cur = Some(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_and_picks_voices() {
        assert_eq!(clean("  Hello\n\tworld\u{7}  "), "Hello world");
        assert_eq!(clean(&"a".repeat(500)).len(), 300);
        assert_eq!(voice_for("uk"), "uk");
        assert_eq!(voice_for("ru"), "ru");
        assert_eq!(voice_for("de"), "de");
        assert_eq!(voice_for("pt_BR"), "pt-br");
    }
}
