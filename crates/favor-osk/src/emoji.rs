//! The page of emoji: the pictures and the list are those of the clipboard panel.

use std::path::PathBuf;

use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{EmojiItem, Osk};

const LIST: &str = include_str!("../../favor-clip/data/emoji.tsv");
const ATLAS: &[u8] = include_bytes!("../../favor-clip/ui/emoji-atlas.png");
/// Width of a picture in the atlas.
const PICTURE: u32 = 64;
const ROW: f32 = 54.0;
const GAP: f32 = 10.0;
/// As many as fit in two rows of a phone.
const RECENT: usize = 24;

pub struct Emoji {
    /// Text, category, picture.
    all: Vec<(String, String, Image)>,
}

fn recent_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/emoji-recent"))
}

fn recent() -> Vec<String> {
    recent_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
}

pub fn remember(text: &str) {
    let Some(path) = recent_path() else { return };
    let mut r = recent();
    r.retain(|x| x != text);
    r.insert(0, text.to_string());
    r.truncate(RECENT);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, r.join("\n") + "\n");
}

impl Emoji {
    pub fn load() -> Self {
        let atlas = image::load_from_memory_with_format(ATLAS, image::ImageFormat::Png).map(|a| a.into_rgba8()).unwrap_or_default();
        let cols = (atlas.width() / PICTURE).max(1);
        let rows = LIST.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty());
        let all = rows.enumerate().map(|(i, line)| {
            let mut f = line.split('\t');
            let (text, category) = (f.next().unwrap_or_default(), f.next().unwrap_or_default());
            let i = i as u32;
            let cell = image::imageops::crop_imm(&atlas, (i % cols) * PICTURE, (i / cols) * PICTURE, PICTURE, PICTURE).to_image();
            let picture = if cell.as_raw().len() == (PICTURE * PICTURE * 4) as usize {
                Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(cell.as_raw(), PICTURE, PICTURE))
            } else {
                Image::default()
            };
            (text.to_string(), category.to_string(), picture)
        });
        Self { all: all.collect() }
    }

    /// Lays them out for this width: the recent ones, then one category after another.
    pub fn show(&self, ui: &Osk, width: f32) {
        let cols = ((width / 54.0) as usize).max(1);
        let mut groups: Vec<Vec<&(String, String, Image)>> = Vec::new();
        let recent: Vec<_> = recent().iter().filter_map(|t| self.all.iter().find(|e| e.0 == *t)).take(cols.max(8)).collect();
        if !recent.is_empty() {
            groups.push(recent);
        }
        for e in &self.all {
            match groups.last_mut() {
                Some(g) if g.last().is_some_and(|l| l.1 == e.1) && groups_are_whole(g, &self.all) => g.push(e),
                _ => groups.push(vec![e]),
            }
        }
        let (mut items, mut tops, mut tabs, mut y) = (Vec::new(), Vec::new(), Vec::new(), 0.0);
        for g in &groups {
            tops.push(y);
            tabs.push(g[0].2.clone());
            for (i, e) in g.iter().enumerate() {
                items.push(EmojiItem { sprite: e.2.clone(), text: e.0.as_str().into(), col: (i % cols) as i32, top: y + (i / cols) as f32 * ROW });
            }
            y += g.len().div_ceil(cols) as f32 * ROW + GAP;
        }
        ui.set_emoji_cell(width / cols as f32);
        ui.set_emoji_content(y);
        ui.set_emoji_tops(ModelRc::new(VecModel::from(tops)));
        ui.set_emoji_tabs(ModelRc::new(VecModel::from(tabs)));
        ui.set_emoji(ModelRc::new(VecModel::from(items)));
    }
}

/// The group is a category from its first emoji on, not the recent ones.
fn groups_are_whole(group: &[&(String, String, Image)], all: &[(String, String, Image)]) -> bool {
    let first = all.iter().position(|e| e.1 == group[0].1);
    first.is_some_and(|i| all.get(i + group.len() - 1).is_some_and(|e| e.0 == group[group.len() - 1].0) && all[i].0 == group[0].0)
}
