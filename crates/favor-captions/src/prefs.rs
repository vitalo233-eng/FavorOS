//! The person's own choices, `~/.config/favor-captions.toml`: the program runs as the person,
//! who cannot write the system's settings.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub use favor_config::captions::CaptionsConfig;

pub fn path(home: &Path) -> PathBuf {
    home.join(".config/favor-captions.toml")
}

/// The own file, else what the system's settings had.
pub fn load(home: &Path, system: &CaptionsConfig) -> CaptionsConfig {
    let own = fs::read_to_string(path(home)).ok().and_then(|t| toml::from_str(&t).ok());
    in_range(own.unwrap_or_else(|| system.clone()))
}

fn in_range(mut c: CaptionsConfig) -> CaptionsConfig {
    c.font_size = c.font_size.clamp(14, 48);
    c.opacity_pct = c.opacity_pct.clamp(25, 95);
    c.max_lines = c.max_lines.clamp(1, 5);
    let known = c.source_lang.len() <= 3 && c.source_lang.bytes().all(|b| b.is_ascii_lowercase());
    if c.source_lang.is_empty() || !(known || c.source_lang == "auto") {
        c.source_lang = "auto".into();
    }
    c
}

pub fn save(home: &Path, c: &CaptionsConfig) -> io::Result<()> {
    let to = path(home);
    fs::create_dir_all(to.parent().unwrap_or(home))?;
    let text = toml::to_string_pretty(c).map_err(io::Error::other)?;
    write_whole(&to, text.as_bytes())
}

/// Either the old file or the whole new one.
pub fn write_whole(to: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = to.with_extension(format!("{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let done = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, to));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_choices_stay_and_strange_ones_are_brought_back() {
        let t = tempfile::tempdir().unwrap();
        let system = CaptionsConfig { translate_to_english: true, ..Default::default() };
        assert!(load(t.path(), &system).translate_to_english);
        let c = CaptionsConfig { font_size: 30, position: "top".into(), source_lang: "uk".into(), ..Default::default() };
        save(t.path(), &c).unwrap();
        assert_eq!(load(t.path(), &system), c);
        fs::write(path(t.path()), "font_size = 255\nmax_lines = 0\nsource_lang = \"--help\"\n").unwrap();
        let c = load(t.path(), &system);
        assert_eq!((c.font_size, c.max_lines, c.source_lang.as_str()), (48, 1, "auto"));
        fs::write(path(t.path()), "not toml [").unwrap();
        assert_eq!(load(t.path(), &system), system);
    }
}
