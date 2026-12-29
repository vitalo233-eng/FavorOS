//! FavorOS clipboard history and emoji panel (Super+V / Super+.).
//!
//! History is kept by the compositor in `$XDG_RUNTIME_DIR/favor-clip/` (see
//! `favor-comp/src/clip_history.rs`); this panel shows it and asks the compositor to paste the
//! chosen entry or to type an emoji/symbol (`clipboard …` on the favor-comp socket). The
//! compositor closes the panel when it loses focus.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::include_modules!();

const EMOJI_TSV: &str = include_str!("../data/emoji.tsv");
const SYMBOLS: &str = "— – « » „ “ ” ‘ ’ … • · ° ± × ÷ ≈ ≠ ≤ ≥ ∞ √ ∑ ∆ π µ Ω α β γ λ σ φ € ₴ ₽ $ £ ¥ ¢ © ® ™ § ¶ † ‰ № ½ ¼ ¾ ² ³ ¹ ← → ↑ ↓ ↔ ⇒ ⇔ ✓ ✗ ★ ☆ ♥ ♦ ♣ ♠ ♪ ☺ ☼ ☂ ✉ ☎ ⌘ ⌥ ⇧ ⏎ ⌫";

pub struct Emoji {
    pub text: String,
    pub category: String,
    /// Lowercase keywords in all UI languages.
    pub keywords: String,
}

pub fn parse_emoji(tsv: &str) -> Vec<Emoji> {
    tsv.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Emoji {
                text: f[0].to_string(),
                category: f.get(1).unwrap_or(&"").to_string(),
                keywords: f.get(2..).map(|k| k.join(" ")).unwrap_or_default().to_lowercase(),
            }
        })
        .collect()
}

/// Indices matching every word of `query` (prefix match on keywords).
pub fn search(all: &[Emoji], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
    all.iter()
        .enumerate()
        .filter(|(_, e)| words.iter().all(|w| e.keywords.split_whitespace().any(|k| k.starts_with(w.as_str())) || e.text == *w))
        .map(|(i, _)| i)
        .collect()
}

pub const CATEGORIES: [&str; 9] = ["smileys", "people", "animals", "food", "activity", "travel", "objects", "symbols", "flags"];

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/run"))
}

fn recent_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/emoji-recent"))
}

fn load_recent() -> Vec<String> {
    recent_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
}

fn remember(text: &str) {
    let mut r = load_recent();
    r.retain(|x| x != text);
    r.insert(0, text.to_string());
    // The on-screen keyboard shows more of them.
    r.truncate(24);
    if let Some(p) = recent_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, r.join("\n") + "\n");
    }
}

/// Sends one command to favor-comp and waits for its one-line reply.
fn comp(cmd: &str) -> Option<String> {
    let path = runtime_dir().join("favor-comp.sock");
    let mut s = UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(format!("{}\n", cmd.replace('\n', " ")).as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

fn load_clips() -> Vec<ClipItem> {
    let dir = runtime_dir().join("favor-clip");
    let index = std::fs::read_to_string(dir.join("index.tsv")).unwrap_or_default();
    index
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let id: i32 = f.first()?.parse().ok()?;
            let pinned = f.get(1) == Some(&"1");
            let is_image = f.get(2) == Some(&"image");
            let (text, image) = if is_image {
                (SharedString::new(), slint::Image::load_from_path(&dir.join(format!("{id}.png"))).unwrap_or_default())
            } else {
                let t = std::fs::read(dir.join(format!("{id}.txt"))).ok()?;
                let t = String::from_utf8_lossy(&t);
                let preview: String = t.trim().chars().take(400).collect();
                (preview.into(), slint::Image::default())
            };
            Some(ClipItem { id, text, is_image, image, pinned })
        })
        .collect()
}

/// The emoji pictures (one per entry of `data/emoji.tsv`, in order), cut once from the atlas:
/// 20 × 20 cells of 64 px.
fn emoji_sprites() -> Vec<slint::Image> {
    const CELL: u32 = 64;
    let Ok(atlas) = image::load_from_memory_with_format(include_bytes!("../ui/emoji-atlas.png"), image::ImageFormat::Png)
    else {
        return Vec::new();
    };
    let atlas = atlas.into_rgba8();
    let cols = atlas.width() / CELL;
    let rows = atlas.height() / CELL;
    (0..cols * rows)
        .map(|i| {
            let cell = image::imageops::crop_imm(&atlas, (i % cols) * CELL, (i / cols) * CELL, CELL, CELL).to_image();
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(cell.as_raw(), CELL, CELL);
            slint::Image::from_rgba8(buf)
        })
        .collect()
}

fn emoji_model(all: &[Emoji], sprites: &[slint::Image], idx: &[usize]) -> ModelRc<EmojiItem> {
    ModelRc::new(VecModel::from(
        idx.iter()
            .map(|&i| EmojiItem { sprite: sprites.get(i).cloned().unwrap_or_default(), text: all[i].text.as_str().into() })
            .collect::<Vec<_>>(),
    ))
}

/// The text of an entry, to be changed (`EditTextActivity` of Android): "Done" makes it the clipboard.
fn edit(settings: &favor_config::Settings, id: u64) -> Result<(), Box<dyn std::error::Error>> {
    let dir = runtime_dir().join("favor-clip");
    let text = String::from_utf8_lossy(&std::fs::read(dir.join(format!("{id}.txt")))?).into_owned();
    let ui = ClipEditor::new()?;
    // The sign of the text editor in the dock and among the open programs.
    favor_ui::init_app("favor-text", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_text(text.as_str().into());
    ui.on_done({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let now = ui.get_text();
            if now.as_str() != text {
                let at = dir.join("edited.txt");
                if let Err(e) = write_private(&at, now.as_bytes()) {
                    eprintln!("favor-clip: {}: {e}", at.display());
                } else {
                    let _ = comp("clipboard edited");
                }
            }
            let _ = slint::quit_event_loop();
        }
    });
    ui.on_share(move || {
        let near = std::env::current_exe().ok().map(|p| p.with_file_name("favor-share")).filter(|p| p.is_file());
        let file = runtime_dir().join("favor-clip").join(format!("{id}.txt"));
        if let Err(e) = std::process::Command::new(near.unwrap_or_else(|| "favor-share".into())).arg(file).spawn() {
            eprintln!("favor-clip: favor-share: {e}");
        }
    });
    ui.run()?;
    Ok(())
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(bytes)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [what, id] = &args[..] {
        if what == "--edit" {
            return edit(&settings, id.parse()?);
        }
    }
    let ui = ClipPanel::new()?;
    favor_ui::init_app("favor-clip", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    let all = Rc::new(parse_emoji(EMOJI_TSV));
    let sprites = Rc::new(emoji_sprites());
    let first_of: Vec<slint::Image> = CATEGORIES
        .iter()
        .map(|c| sprites.get(all.iter().position(|e| e.category == *c).unwrap_or(0)).cloned().unwrap_or_default())
        .collect();
    ui.set_category_icons(ModelRc::new(VecModel::from(first_of)));
    ui.set_emoji(emoji_model(&all, &sprites, &(0..all.len()).collect::<Vec<_>>()));
    let recent: Vec<usize> = load_recent().iter().filter_map(|t| all.iter().position(|e| e.text == *t)).take(8).collect();
    ui.set_recent(emoji_model(&all, &sprites, &recent));
    ui.set_symbols(ModelRc::new(VecModel::from(SYMBOLS.split(' ').map(SharedString::from).collect::<Vec<_>>())));
    ui.set_clips(ModelRc::new(VecModel::from(load_clips())));
    if std::env::args().any(|a| a == "--emoji") {
        ui.set_tab(1);
    }

    {
        let (all, sprites) = (all.clone(), sprites.clone());
        let weak = ui.as_weak();
        ui.on_search(move |q| {
            if let Some(ui) = weak.upgrade() {
                let idx = if q.trim().is_empty() { (0..all.len()).collect() } else { search(&all, &q) };
                ui.set_emoji(emoji_model(&all, &sprites, &idx));
            }
        });
    }
    {
        let (all, sprites) = (all.clone(), sprites.clone());
        let weak = ui.as_weak();
        ui.on_pick_category(move |c| {
            if let Some(ui) = weak.upgrade() {
                let idx: Vec<usize> = match CATEGORIES.get(c.max(0) as usize).filter(|_| c >= 0) {
                    Some(cat) => (0..all.len()).filter(|&i| all[i].category == *cat).collect(),
                    None => (0..all.len()).collect(),
                };
                ui.set_emoji(emoji_model(&all, &sprites, &idx));
            }
        });
    }
    let reload = {
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let clips = load_clips();
                ui.set_current(ui.get_current().min(clips.len() as i32 - 1).max(0));
                ui.set_clips(ModelRc::new(VecModel::from(clips)));
            }
        }
    };
    ui.on_paste_clip(|id| {
        let _ = comp(&format!("clipboard paste {id}"));
        let _ = slint::quit_event_loop();
    });
    ui.on_type_text(|t| {
        remember(&t);
        let _ = comp(&format!("clipboard type {t}"));
        let _ = slint::quit_event_loop();
    });
    {
        let reload = reload.clone();
        ui.on_pin_clip(move |id| {
            let _ = comp(&format!("clipboard pin {id}"));
            reload();
        });
    }
    {
        let reload = reload.clone();
        ui.on_remove_clip(move |id| {
            let _ = comp(&format!("clipboard delete {id}"));
            reload();
        });
    }
    ui.on_clear_clips(move || {
        let _ = comp("clipboard clear");
        reload();
    });
    ui.on_close_panel(|| {
        let _ = slint::quit_event_loop();
    });
    // Closed by the compositor (focus lost / Super+V again): exit right away.
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_data_and_search() {
        let all = parse_emoji(EMOJI_TSV);
        assert!(all.len() > 300);
        for c in CATEGORIES {
            assert!(all.iter().any(|e| e.category == c), "{c}");
        }
        let names = |q: &str| search(&all, q).iter().map(|&i| all[i].text.clone()).collect::<Vec<_>>();
        assert!(names("кот").contains(&"🐱".to_string()));
        assert!(names("cat").contains(&"🐱".to_string()));
        assert!(names("серд").contains(&"❤️".to_string()));
        assert!(names("пицц").contains(&"🍕".to_string()));
        assert!(names("zzzzqq").is_empty());
        // The atlas is 20 sprites wide with 64 px cells and must cover every emoji.
        let rows = all.len().div_ceil(20);
        let png = include_bytes!("../ui/emoji-atlas.png");
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        assert_eq!(h as usize, rows * 64);
        // Cut into one small picture per cell.
        let sprites = emoji_sprites();
        assert!(sprites.len() >= all.len());
        assert_eq!((sprites[0].size().width, sprites[0].size().height), (64, 64));
    }
}
