//! The quick bar of FavorOS (Super+Space): programs, open windows, files, settings pages,
//! profiles, clipboard history and a calculator in one field.
//!
//! Everything is read by threads; matching runs over plain strings in memory, so typing never
//! waits for the disk.

pub mod calc;
pub mod desktop;
pub mod history;
pub mod pages;
/// The shell's own reading of menu entries: the bar starts programs exactly as the menu does.
#[path = "../../favor-shell/src/apps.rs"]
#[allow(dead_code)]
pub mod apps;
#[path = "../../favor-shell/src/file_search.rs"]
#[allow(dead_code)]
pub mod file_search;

use apps::App;
use desktop::{Clip, OpenWindow};
use favor_config::tr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Calculation,
    Window,
    App,
    Setting,
    Profile,
    File,
    Clip,
}

/// What the bar searches in (the chips under the field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    All,
    Apps,
    Windows,
    Files,
    Settings,
    Clipboard,
}

impl Scope {
    pub const ALL: [Scope; 6] = [Scope::All, Scope::Apps, Scope::Windows, Scope::Files, Scope::Settings, Scope::Clipboard];

    fn has(self, k: Kind) -> bool {
        match self {
            Scope::All => true,
            Scope::Apps => k == Kind::App,
            Scope::Windows => k == Kind::Window,
            Scope::Files => k == Kind::File,
            Scope::Settings => matches!(k, Kind::Setting | Kind::Profile),
            Scope::Clipboard => k == Kind::Clip,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Puts the text on the clipboard and into the window underneath.
    Paste(String),
    Focus(u64),
    /// Id of a menu entry.
    Launch(String),
    Page(&'static str),
    Profile(String),
    Open { path: PathBuf, is_dir: bool },
    PasteClip(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Icon {
    /// `Icon=` of a menu entry.
    Named(String),
    /// One of the pictures the window has itself.
    Glyph(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    pub icon: Icon,
    pub action: Action,
    pub score: i32,
}

/// Everything the bar knows; the parts arrive one after another from the threads.
#[derive(Default)]
pub struct Index {
    pub apps: Vec<App>,
    pub windows: Vec<OpenWindow>,
    pub clips: Vec<Clip>,
    /// Id and shown name.
    pub profiles: Vec<(String, String)>,
    pub files: Option<file_search::FileSearch>,
    pub history: history::History,
    pub favor_root: PathBuf,
}

/// Rows of one kind among all results; the chip of the kind shows the rest.
fn limit(k: Kind) -> usize {
    match k {
        Kind::Calculation => 1,
        Kind::App => 6,
        Kind::Window | Kind::Setting => 4,
        Kind::Profile | Kind::Clip => 3,
        Kind::File => file_search::MAX_RESULTS,
    }
}

impl Index {
    pub fn search(&self, query: &str, scope: Scope) -> Vec<Hit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.at_rest(scope);
        }
        let mut hits = Vec::new();
        if scope == Scope::All {
            if let Some(a) = calc::evaluate(query) {
                hits.push(Hit { kind: Kind::Calculation, title: a.value.clone(), subtitle: a.note, icon: Icon::Glyph("calc"), action: Action::Paste(a.value), score: 10_000 });
            }
        }
        // The same keys typed in the other layout: "ашкуащч" finds Firefox.
        let swapped = other_layout(&q);
        let rank = |fields: &Fields| best(fields, &q).max(swapped.as_deref().and_then(|s| best(fields, s)).map(|s| s - 60));
        if scope.has(Kind::Window) {
            for w in &self.windows {
                let app = apps::for_window(&self.apps, &w.app_id);
                let name = app.map(|a| a.name.to_lowercase()).unwrap_or_default();
                if let Some(s) = rank(&Fields { title: &w.title.to_lowercase(), also: &[&name, &w.app_id.to_lowercase()], words: "" }) {
                    hits.push(Hit { score: s + 45, ..self.window_hit(w) });
                }
            }
        }
        if scope.has(Kind::App) {
            for a in &self.apps {
                let words = format!("{} {}", a.keywords.join(" "), a.comment).to_lowercase();
                let f = Fields { title: &a.name.to_lowercase(), also: &[&a.generic.to_lowercase(), &a.id.to_lowercase()], words: &words };
                if let Some(s) = rank(&f) {
                    hits.push(Hit { score: s + 40 + self.history.weight(&a.id), ..app_hit(a) });
                }
            }
        }
        if scope.has(Kind::Setting) {
            for p in pages::pages() {
                if let Some(s) = rank(&Fields { title: &p.title.to_lowercase(), also: &[], words: p.keywords }) {
                    hits.push(Hit { score: s + 20, ..page_hit(&p) });
                }
            }
        }
        if scope.has(Kind::Profile) {
            let words = tr!("профиль режим", "profile mode", "профіль режим");
            for (id, name) in &self.profiles {
                if let Some(s) = rank(&Fields { title: &name.to_lowercase(), also: &[id], words: &words }) {
                    hits.push(Hit { score: s + 15, ..profile_hit(id, name) });
                }
            }
        }
        if scope.has(Kind::File) {
            hits.extend(self.file_hits(&q));
        }
        if scope.has(Kind::Clip) && (scope == Scope::Clipboard || q.chars().count() >= 2) {
            for c in &self.clips {
                if let Some(s) = rank(&Fields { title: &c.text.to_lowercase(), also: &[], words: "" }) {
                    hits.push(Hit { score: s.min(500) - 40, ..clip_hit(c) });
                }
            }
        }
        arrange(hits, scope)
    }

    /// Before anything is typed: open windows and the programs used most.
    fn at_rest(&self, scope: Scope) -> Vec<Hit> {
        let mut hits = Vec::new();
        if scope.has(Kind::Window) {
            hits.extend(self.windows.iter().map(|w| self.window_hit(w)));
        }
        if scope.has(Kind::App) {
            hits.extend(self.apps.iter().map(|a| Hit { score: self.history.weight(&a.id), ..app_hit(a) }).filter(|h| scope == Scope::Apps || h.score > 0));
        }
        if scope == Scope::Settings {
            hits.extend(pages::pages().iter().map(page_hit));
            hits.extend(self.profiles.iter().map(|(id, name)| profile_hit(id, name)));
        }
        if scope == Scope::Clipboard {
            hits.extend(self.clips.iter().map(clip_hit));
        }
        arrange(hits, scope)
    }

    fn file_hits(&self, q: &str) -> Vec<Hit> {
        let Some(files) = &self.files else { return vec![] };
        files
            .search(q)
            .into_iter()
            .map(|h| {
                let lower = h.name.to_lowercase();
                let score = match file_search::score(&lower, q) {
                    Some(0) => 640,
                    Some(1) => 420,
                    Some(2) => 300,
                    _ => 160,
                };
                Hit {
                    kind: Kind::File,
                    subtitle: file_search::display_parent(&h, &self.favor_root),
                    icon: Icon::Glyph(if h.is_dir { "folder" } else { file_glyph(&h.path) }),
                    title: h.name,
                    action: Action::Open { path: h.path, is_dir: h.is_dir },
                    score,
                }
            })
            .collect()
    }

    fn window_hit(&self, w: &OpenWindow) -> Hit {
        let app = apps::for_window(&self.apps, &w.app_id);
        let name = app.map(|a| a.name.clone()).unwrap_or_else(|| w.app_id.clone());
        Hit {
            kind: Kind::Window,
            title: if w.title.trim().is_empty() { name.clone() } else { one_line(&w.title) },
            subtitle: if w.minimized { tr!("{} — свёрнуто", "{} — minimized", "{} — згорнуто", name) } else { name },
            icon: app.map(|a| Icon::Named(a.icon.clone())).unwrap_or(Icon::Glyph("window")),
            action: Action::Focus(w.id),
            score: 0,
        }
    }

    pub fn app(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.id == id)
    }
}

/// Kinds keep together, the kind with the best match first; inside a kind by score.
fn arrange(mut hits: Vec<Hit>, scope: Scope) -> Vec<Hit> {
    let mut top = [i32::MIN; 7];
    for h in &hits {
        let t = &mut top[h.kind as usize];
        *t = (*t).max(h.score);
    }
    // The order things came in (menu, clipboard, windows) stays for equal scores.
    hits.sort_by(|a, b| {
        top[b.kind as usize].cmp(&top[a.kind as usize]).then(a.kind.cmp(&b.kind)).then(b.score.cmp(&a.score))
    });
    if scope == Scope::All {
        let mut seen = [0usize; 7];
        hits.retain(|h| {
            seen[h.kind as usize] += 1;
            seen[h.kind as usize] <= limit(h.kind)
        });
    } else {
        hits.truncate(200);
    }
    hits
}

struct Fields<'a> {
    title: &'a str,
    also: &'a [&'a str],
    words: &'a str,
}

/// Every word of the query must be found; a word at the start of the name counts most.
fn best(f: &Fields, q: &str) -> Option<i32> {
    if f.title == q {
        return Some(1000);
    }
    if f.title.starts_with(q) {
        return Some(760);
    }
    let starts = |text: &str, t: &str| text.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(t));
    let mut sum = 0;
    let mut n = 0;
    for t in q.split_whitespace() {
        n += 1;
        sum += if starts(f.title, t) {
            560
        } else if f.also.iter().any(|a| starts(a, t)) {
            400
        } else if f.title.contains(t) {
            320
        } else if starts(f.words, t) {
            240
        } else if t.chars().count() >= 3 && f.also.iter().any(|a| a.contains(t)) {
            160
        } else {
            return None;
        };
    }
    (n > 0).then(|| sum / n)
}

const LATIN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
const CYRILLIC: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";

/// The query as the same keys of the other layout, when that changes anything.
pub fn other_layout(q: &str) -> Option<String> {
    let to_cyrillic = !q.chars().any(|c| CYRILLIC.contains(c) || matches!(c, 'і' | 'ї' | 'є' | 'ґ'));
    let out: String = q
        .chars()
        .map(|c| {
            let c = match c {
                'і' => 'ы',
                'ї' => 'ъ',
                'є' => 'э',
                c => c,
            };
            let (from, to) = if to_cyrillic { (LATIN, CYRILLIC) } else { (CYRILLIC, LATIN) };
            from.chars().position(|f| f == c).and_then(|i| to.chars().nth(i)).unwrap_or(c)
        })
        .collect();
    (out != q).then_some(out)
}

fn app_hit(a: &App) -> Hit {
    let sub = if a.generic.is_empty() || a.generic == a.name { &a.comment } else { &a.generic };
    Hit { kind: Kind::App, title: a.name.clone(), subtitle: one_line(sub), icon: Icon::Named(a.icon.clone()), action: Action::Launch(a.id.clone()), score: 0 }
}

fn page_hit(p: &pages::Page) -> Hit {
    Hit { kind: Kind::Setting, title: p.title.clone(), subtitle: tr!("Настройки", "Settings", "Налаштування"), icon: Icon::Glyph(p.name), action: Action::Page(p.name), score: 0 }
}

fn profile_hit(id: &str, name: &str) -> Hit {
    Hit { kind: Kind::Profile, title: name.to_string(), subtitle: tr!("Включить профиль", "Turn the profile on", "Увімкнути профіль"), icon: Icon::Glyph("profile"), action: Action::Profile(id.to_string()), score: 0 }
}

fn clip_hit(c: &Clip) -> Hit {
    Hit {
        kind: Kind::Clip,
        title: c.text.clone(),
        subtitle: if c.pinned { tr!("Закреплено в буфере обмена", "Pinned in the clipboard", "Закріплено в буфері обміну") } else { tr!("Из буфера обмена", "From the clipboard", "З буфера обміну") },
        icon: Icon::Glyph("clip"),
        action: Action::PasteClip(c.id),
        score: 0,
    }
}

pub(crate) fn one_line(s: &str) -> String {
    let mut out = String::new();
    for w in s.split_whitespace() {
        if out.chars().count() > 200 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(w.chars().take(200));
    }
    out
}

fn file_glyph(p: &Path) -> &'static str {
    use favor_fileops::fsops::{kind_of, Kind as K};
    match kind_of(p, false) {
        K::Image => "image",
        K::Video => "video",
        K::Audio => "audio",
        K::Archive => "archive",
        K::Pdf => "pdf",
        _ => "file",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, extra: &str) -> App {
        apps::parse_desktop(id, &format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/bin/{id} %U\n{extra}"), "en").unwrap()
    }

    fn index() -> Index {
        Index {
            apps: vec![
                app("firefox", "Firefox", "GenericName=Web Browser\nKeywords=internet;web;\n"),
                app("org.gnome.Calculator", "Calculator", "Keywords=math;\n"),
                app("favor-files", "Files", "Comment=Browse the files\n"),
            ],
            windows: vec![
                OpenWindow { id: 4, app_id: "firefox".into(), title: "Weather in Kyiv".into(), minimized: true, ..Default::default() },
                OpenWindow { id: 9, app_id: "mystery".into(), title: "".into(), minimized: false, ..Default::default() },
            ],
            clips: vec![Clip { id: 7, text: "ssh admin@server".into(), pinned: false }],
            profiles: vec![("night".into(), "Night".into())],
            ..Default::default()
        }
    }

    #[test]
    fn finds_each_kind() {
        let ix = index();
        let first = |q: &str| ix.search(q, Scope::All).into_iter().next().map(|h| h.action);
        assert_eq!(first("firef"), Some(Action::Launch("firefox".into())));
        assert_eq!(first("browser"), Some(Action::Launch("firefox".into())));
        assert_eq!(first("weather"), Some(Action::Focus(4)));
        assert_eq!(first("12*12"), Some(Action::Paste("144".into())));
        assert_eq!(first("bluetooth"), Some(Action::Page("bluetooth")));
        assert_eq!(first("night"), Some(Action::Profile("night".into())));
        assert_eq!(first("admin@"), Some(Action::PasteClip(7)));
        assert_eq!(first("zzzz"), None);
    }

    #[test]
    fn a_query_in_the_wrong_layout_is_understood() {
        assert_eq!(other_layout("ашкуащч").as_deref(), Some("firefox"));
        assert_eq!(other_layout("yfcnhjqrb").as_deref(), Some("настройки"));
        assert_eq!(other_layout("123"), None);
        assert_eq!(index().search("ашкуащч", Scope::All)[0].action, Action::Launch("firefox".into()));
    }

    #[test]
    fn scopes_keep_to_their_kind() {
        let ix = index();
        assert!(ix.search("", Scope::Clipboard).iter().all(|h| h.kind == Kind::Clip));
        assert_eq!(ix.search("", Scope::Apps).len(), 3);
        assert_eq!(ix.search("", Scope::Windows).len(), 2);
        assert!(ix.search("fire", Scope::Settings).iter().all(|h| h.kind == Kind::Setting));
        // Nothing typed: windows, and only programs that were used.
        assert!(ix.search("", Scope::All).iter().all(|h| h.kind == Kind::Window));
    }

    #[test]
    fn used_programs_come_first() {
        let mut ix = index();
        ix.history.used("favor-files", 1_000_000);
        ix.history.used("favor-files", 1_000_001);
        let rest = ix.search("", Scope::All);
        assert!(rest.iter().any(|h| h.action == Action::Launch("favor-files".into())));
        let fi = ix.search("fi", Scope::Apps);
        assert_eq!(fi[0].action, Action::Launch("favor-files".into()), "both start with fi, the used one wins");
    }

    #[test]
    fn a_window_without_a_title_shows_its_program() {
        let ix = index();
        let w = ix.search("", Scope::Windows);
        assert!(w.iter().any(|h| h.title == "mystery"));
        assert!(w.iter().any(|h| h.icon == Icon::Named(String::new()) && h.title == "Weather in Kyiv"));
    }
}
