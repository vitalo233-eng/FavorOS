//! What installed Windows programs add to the menu of files and folders: the commands they wrote
//! into the registry (`HKCR\*\shell\…`) and the shell extensions (`shellex\ContextMenuHandlers`),
//! which `favor-win shell-menu` asks inside the Windows layer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use favor_sysroot::WinSysroot;
use serde::{Deserialize, Serialize};

use crate::winreg::{self, Key};

/// As in Windows: with more files a command that starts once per file is not offered.
const MOST_FILES: usize = 15;
/// Menus inside menus.
const DEEPEST: usize = 4;

/// A small picture beside an entry: RGBA, not premultiplied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// An entry of the menu.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// What `favor-win shell-menu run` takes. Empty for a line between entries.
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub: Vec<Item>,
}

impl Item {
    pub fn is_line(&self) -> bool {
        self.id.is_empty() && self.label.is_empty()
    }
}

/// A shell extension: a library of the program that builds its part of the menu itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handler {
    /// `{23170F69-40C1-278A-1000-000100020000}`
    pub clsid: String,
    /// Windows path of its library.
    pub library: String,
}

/// What the menu is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// The selected files and folders.
    Items,
    /// The empty place of an open folder.
    Background,
}

/// The part of the registry the menu is made of.
#[derive(Debug, Default)]
pub struct Registry {
    keys: BTreeMap<String, Key>,
}

const CLASSES: &str = "software\\classes\\";
const STORE: &str = "software\\microsoft\\windows\\currentversion\\explorer\\commandstore\\shell\\";
const BLOCKED: &str = "software\\microsoft\\windows\\currentversion\\shell extensions\\blocked";

fn wanted(key: &str) -> bool {
    let Some(class) = key.strip_prefix(CLASSES) else {
        return key.starts_with(STORE) || key == BLOCKED;
    };
    if let Some(rest) = class.strip_prefix("clsid\\") {
        return rest.ends_with("\\inprocserver32");
    }
    let big = ["interface\\", "typelib\\", "wow6432node\\", "installer\\", "appid\\", "record\\"];
    !big.iter().any(|b| class.starts_with(b))
}

impl Registry {
    /// `machine` is `system.reg`, `user` is `user.reg`, which wins.
    pub fn from_text(machine: &str, user: &str) -> Self {
        let mut keys: BTreeMap<String, Key> = BTreeMap::new();
        for k in winreg::parse(machine, &wanted).into_iter().chain(winreg::parse(user, &wanted)) {
            match keys.entry(k.name.to_lowercase()) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(k);
                }
                std::collections::btree_map::Entry::Occupied(mut o) => {
                    let old = o.get_mut();
                    for (n, d) in k.values {
                        old.values.retain(|(o, _)| !o.eq_ignore_ascii_case(&n));
                        old.values.push((n, d));
                    }
                }
            }
        }
        Self { keys }
    }

    /// Reads the files again only after they changed.
    pub fn of(sysroot: &WinSysroot) -> Arc<Self> {
        type Kept = Option<(PathBuf, [Option<SystemTime>; 2], Arc<Registry>)>;
        static KEPT: Mutex<Kept> = Mutex::new(None);
        let prefix = sysroot.wine_prefix();
        let files = ["system.reg", "user.reg"].map(|f| prefix.join(f));
        let times = [&files[0], &files[1]].map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok());
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, t, r)) = &*kept {
            if *p == prefix && *t == times {
                return r.clone();
            }
        }
        let [machine, user] = [&files[0], &files[1]].map(|f| std::fs::read(f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default());
        let r = Arc::new(Self::from_text(&machine, &user));
        *kept = Some((prefix, times, r.clone()));
        r
    }

    fn key(&self, name: &str) -> Option<&Key> {
        self.keys.get(&name.to_lowercase())
    }

    /// The keys right below `parent`, in the order of their names.
    fn below<'a>(&'a self, parent: &str) -> impl Iterator<Item = (&'a str, &'a Key)> {
        let start = format!("{}\\", parent.to_lowercase());
        self.keys.range(start.clone()..).take_while({
            let start = start.clone();
            move |(k, _)| k.starts_with(&start)
        }).filter_map(move |(k, v)| {
            let rest = &k[start.len()..];
            (!rest.is_empty() && !rest.contains('\\')).then(|| (v.name.rsplit('\\').next().unwrap_or(""), v))
        })
    }

    /// Names right below `parent`, also of keys that only have keys below them: Wine writes those
    /// without a line of their own when they hold nothing.
    fn names_below(&self, parent: &str) -> Vec<String> {
        let start = format!("{}\\", parent.to_lowercase());
        let mut out: Vec<String> = Vec::new();
        for (k, v) in self.keys.range(start.clone()..).take_while(|(k, _)| k.starts_with(&start)) {
            let first = k[start.len()..].split('\\').next().unwrap_or("");
            if !first.is_empty() && out.last().is_none_or(|l| !l.eq_ignore_ascii_case(first)) {
                // The name as the program wrote it.
                let at = parent.split('\\').count();
                out.push(v.name.split('\\').nth(at).unwrap_or(first).to_string());
            }
        }
        out
    }

    /// The classes a file or folder belongs to, the most special first.
    fn classes(&self, path: &Path, on: On) -> Vec<String> {
        if on == On::Background {
            return vec!["Directory\\Background".into()];
        }
        if path.is_dir() {
            return ["Directory", "Folder", "AllFilesystemObjects"].map(String::from).to_vec();
        }
        let mut out = Vec::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_lowercase())) {
            let key = self.key(&format!("{CLASSES}{ext}"));
            if let Some(progid) = key.and_then(|k| k.text("")).filter(|p| !p.is_empty()) {
                out.push(progid.to_string());
            }
            if let Some(kind) = key.and_then(|k| k.text("PerceivedType")).filter(|p| !p.is_empty()) {
                out.push(format!("SystemFileAssociations\\{kind}"));
            }
            out.push(format!("SystemFileAssociations\\{ext}"));
            out.push(ext);
        }
        out.extend(["*", "AllFilesystemObjects"].map(String::from));
        out
    }

    /// Classes every one of the paths belongs to: a menu for several files holds what fits all.
    fn common_classes(&self, paths: &[PathBuf], on: On) -> Vec<String> {
        let mut all = paths.iter().map(|p| self.classes(p, on));
        let Some(mut out) = all.next() else { return Vec::new() };
        for c in all {
            out.retain(|o| c.iter().any(|n| n.eq_ignore_ascii_case(o)));
        }
        out
    }

    /// The commands written into the registry for these files.
    pub fn commands(&self, paths: &[PathBuf], on: On) -> Vec<Item> {
        let mut out: Vec<Item> = Vec::new();
        for class in self.common_classes(paths, on) {
            for item in self.commands_of(&format!("{CLASSES}{class}\\shell"), paths.len(), 0) {
                if !out.iter().any(|o| o.id == item.id || (o.label == item.label && o.sub.is_empty() && item.sub.is_empty())) {
                    out.push(item);
                }
            }
        }
        out
    }

    fn commands_of(&self, shell: &str, files: usize, depth: usize) -> Vec<Item> {
        self.names_below(shell).iter().filter_map(|v| self.command_item(&format!("{shell}\\{v}"), files, depth)).collect()
    }

    fn command_item(&self, key: &str, files: usize, depth: usize) -> Option<Item> {
        let empty = Key { name: key.to_string(), time: 0, values: Vec::new() };
        let k = self.key(key).unwrap_or(&empty);
        let verb = key.rsplit('\\').next().unwrap_or("");
        // Opening is what the file does anyway; printing and starting as administrator have their
        // own places. The other marks hide an entry in Windows too; a condition in the language of
        // the Windows search cannot be answered here.
        let own = ["open", "opennew", "print", "printto", "runas", "explore", "find"];
        let hidden = ["LegacyDisable", "ProgrammaticAccessOnly", "Extended", "AppliesTo"];
        if own.iter().any(|o| verb.eq_ignore_ascii_case(o)) || hidden.iter().any(|h| k.get(h).is_some()) {
            return None;
        }
        let sub = if depth < DEEPEST { self.sub_commands(key, k, files, depth) } else { Vec::new() };
        if sub.is_empty() {
            let command = self.command(key)?;
            if !of_a_program(command) || !fits(k.text("MultiSelectModel"), files) {
                return None;
            }
        }
        // `@file.dll,-101`: a text in a library, which only the program itself knows.
        let named = |t: Option<&str>| t.map(str::trim).filter(|t| !t.is_empty() && !t.starts_with('@')).map(clean_label);
        let label = named(k.text("MUIVerb")).or_else(|| named(k.text(""))).unwrap_or_else(|| verb.to_string());
        Some(Item { id: format!("verb:{}", key.to_lowercase()), label, enabled: true, checked: false, picture: None, sub })
    }

    fn sub_commands(&self, key: &str, k: &Key, files: usize, depth: usize) -> Vec<Item> {
        if let Some(other) = k.text("ExtendedSubCommandsKey").filter(|o| !o.is_empty()) {
            return self.commands_of(&format!("{CLASSES}{other}\\shell"), files, depth + 1);
        }
        match k.text("SubCommands") {
            Some("") => self.commands_of(&format!("{key}\\shell"), files, depth + 1),
            Some(list) => list.split(';').map(str::trim).filter(|v| !v.is_empty()).filter_map(|v| self.command_item(&format!("{STORE}{v}"), files, depth + 1)).collect(),
            None => Vec::new(),
        }
    }

    fn command(&self, verb_key: &str) -> Option<&str> {
        let k = self.key(&format!("{verb_key}\\command"))?;
        // A command that a library carries out has no line to start.
        k.text("").map(str::trim).filter(|c| !c.is_empty() && k.get("DelegateExecute").is_none())
    }

    /// The command line of the entry `id`, when it is one of those offered for these files.
    pub fn command_for(&self, id: &str, paths: &[PathBuf], on: On) -> Option<String> {
        fn has(items: &[Item], id: &str) -> bool {
            items.iter().any(|i| (i.id == id && i.sub.is_empty()) || has(&i.sub, id))
        }
        if !has(&self.commands(paths, on), id) {
            return None;
        }
        self.command(id.strip_prefix("verb:")?).map(str::to_string)
    }

    /// The shell extensions of programs for these files; those of Windows itself stay out.
    pub fn handlers(&self, paths: &[PathBuf], on: On) -> Vec<Handler> {
        let mut out: Vec<Handler> = Vec::new();
        let blocked = self.key(BLOCKED);
        for class in self.common_classes(paths, on) {
            for (name, k) in self.below(&format!("{CLASSES}{class}\\shellex\\ContextMenuHandlers")) {
                let id = |t: &str| (t.len() == 38 && t.starts_with('{') && t.ends_with('}')).then(|| t.to_uppercase());
                let Some(clsid) = k.text("").and_then(|t| id(t.trim())).or_else(|| id(name)) else { continue };
                if out.iter().any(|h| h.clsid == clsid) || blocked.is_some_and(|b| b.get(&clsid).is_some()) {
                    continue;
                }
                let Some(library) = self.key(&format!("{CLASSES}CLSID\\{clsid}\\InprocServer32")).and_then(|k| k.text("")) else { continue };
                if of_a_program(library) {
                    out.push(Handler { clsid, library: library.trim().trim_matches('"').to_string() });
                }
            }
        }
        out
    }
}

/// Names something outside the Windows folder: what the Windows layer brings itself does not.
fn of_a_program(command: &str) -> bool {
    let c = command.to_lowercase().replace('/', "\\");
    let paths = c.match_indices(":\\").filter(|(i, _)| c[..*i].ends_with(|l: char| l.is_ascii_alphabetic()));
    let mut elsewhere = paths.map(|(i, _)| &c[i + 2..]).filter(|rest| !rest.starts_with("windows\\"));
    elsewhere.next().is_some() || ["%programfiles", "%localappdata%", "%appdata%", "%programdata%", "%userprofile%"].iter().any(|v| c.contains(v))
}

fn fits(model: Option<&str>, files: usize) -> bool {
    match model.map(str::to_lowercase).as_deref() {
        Some("single") => files <= 1,
        Some("player") => true,
        _ => files <= MOST_FILES,
    }
}

/// `Add to &archive…\tCtrl+A` → `Add to archive…`
pub fn clean_label(raw: &str) -> String {
    let raw = raw.split('\t').next().unwrap_or("");
    let (mut out, mut it) = (String::new(), raw.chars().peekable());
    while let Some(c) = it.next() {
        match c {
            '&' if it.peek() == Some(&'&') => {
                out.push('&');
                it.next();
            }
            '&' => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// The words of a command line with the place of the file filled in, for one file.
/// `words` is the command line already divided, with the variables of Windows put in.
pub fn fill(words: &[String], file: &str, folder: &str) -> Vec<String> {
    let mut used = false;
    let mut out = Vec::new();
    for w in words {
        if w == "%*" || w == "%~" {
            continue;
        }
        let (mut s, mut it) = (String::new(), w.chars().peekable());
        while let Some(c) = it.next() {
            match (c, it.peek().map(char::to_ascii_lowercase)) {
                ('%', Some('1' | 'l' | 'v' | 'd' | 'u')) => {
                    it.next();
                    s.push_str(file);
                    used = true;
                }
                ('%', Some('w')) => {
                    it.next();
                    s.push_str(folder);
                }
                ('%', Some('%')) => {
                    it.next();
                    s.push('%');
                }
                (c, _) => s.push(c),
            }
        }
        out.push(s);
    }
    // Windows adds the file when the command does not say where it goes.
    if !used && !words.iter().any(|w| w.to_lowercase().contains("%w")) {
        out.push(file.to_string());
    }
    out
}

/// Is there anything of Windows programs for these files? Cheap: read from what is kept.
pub fn anything(sysroot: &WinSysroot, paths: &[PathBuf], on: On) -> (Vec<Item>, bool) {
    if paths.is_empty() {
        return (Vec::new(), false);
    }
    let r = Registry::of(sysroot);
    (r.commands(paths, on), !r.handlers(paths, on).is_empty())
}

fn favor_win(verb: &str, on: On) -> std::process::Command {
    let mut c = std::process::Command::new("favor-win");
    c.args(["shell-menu", verb]);
    if on == On::Background {
        c.arg("--background");
    }
    c
}

/// Asks the shell extensions; this may start the Windows layer, so never from a window's thread.
pub fn ask_handlers(paths: &[PathBuf], on: On) -> Vec<Item> {
    let out = favor_win("list", on).arg("--").args(paths).stdin(std::process::Stdio::null()).output();
    out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default()
}

/// Carries out an entry of the menu.
pub fn run(id: &str, paths: &[PathBuf], on: On) -> std::io::Result<()> {
    favor_win("run", on).arg(format!("--id={id}")).arg("--").args(paths).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: &str = r#"
[Software\\Classes\\*\\shell\\Edit with Pad] 1
@="Edit with &Pad"
"Icon"="C:\\Program Files\\Pad\\pad.exe"

[Software\\Classes\\*\\shell\\Edit with Pad\\command] 1
@="\"C:\\Program Files\\Pad\\pad.exe\" \"%1\""

[Software\\Classes\\*\\shell\\secret] 1
"Extended"=""

[Software\\Classes\\*\\shell\\secret\\command] 1
@="C:\\x\\y.exe %1"

[Software\\Classes\\*\\shell\\one\\command] 1
@="C:\\x\\y.exe %1"

[Software\\Classes\\*\\shell\\one] 1
"MultiSelectModel"="Single"
"MUIVerb"="@C:\\x\\y.exe,-5"

[Software\\Classes\\*\\shellex\\ContextMenuHandlers\\7-Zip] 1
@="{23170F69-40C1-278A-1000-000100020000}"

[Software\\Classes\\*\\shellex\\ContextMenuHandlers\\Own] 1
@="{00000000-0000-0000-0000-000000000001}"

[Software\\Classes\\*\\shellex\\ContextMenuHandlers\\Gone] 1
@="{00000000-0000-0000-0000-000000000002}"

[Software\\Classes\\CLSID\\{23170F69-40C1-278A-1000-000100020000}\\InprocServer32] 1
@="C:\\Program Files\\7-Zip\\7-zip.dll"

[Software\\Classes\\CLSID\\{00000000-0000-0000-0000-000000000001}\\InprocServer32] 1
@="C:\\windows\\system32\\shell32.dll"

[Software\\Classes\\Directory\\shell\\tools] 1
"MUIVerb"="Tools"
"SubCommands"=""

[Software\\Classes\\Directory\\shell\\tools\\shell\\a\\command] 1
@="\"D:\\T\\a.exe\" --dir \"%V\""

[Software\\Classes\\Directory\\shell\\cmd\\command] 1
@="cmd.exe /s /k pushd \"%V\""

[Software\\Classes\\Directory\\Background\\shell\\here\\command] 1
@="\"D:\\T\\a.exe\" \"%V\""

[Software\\Classes\\.pic] 1
@="Pic.File"
"PerceivedType"="image"

[Software\\Classes\\Pic.File\\shell\\open\\command] 1
@="C:\\x\\y.exe %1"

[Software\\Classes\\Pic.File\\shell\\Convert\\command] 1
@="C:\\x\\y.exe /c %1"

[Software\\Classes\\SystemFileAssociations\\image\\shell\\Turn\\command] 1
@="C:\\x\\y.exe /t %1"
"#;

    fn labels(v: &[Item]) -> Vec<&str> {
        v.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn commands_of_programs_only() {
        let d = tempfile::tempdir().unwrap();
        let (txt, pic) = (d.path().join("a.txt"), d.path().join("b.PIC"));
        std::fs::write(&txt, "").unwrap();
        std::fs::write(&pic, "").unwrap();
        let r = Registry::from_text(REG, "[Software\\\\Classes\\\\*\\\\shell\\\\Edit with Pad] 1\n\"MUIVerb\"=\"\\x41f\\x430\\x434\"\n");
        let one = |p: &PathBuf| r.commands(std::slice::from_ref(p), On::Items);
        // The words of the person win over those of the machine; what is hidden in Windows is here too.
        assert_eq!(labels(&one(&txt)), ["Пад", "one"]);
        assert_eq!(labels(&one(&pic)), ["Convert", "Turn", "Пад", "one"]);
        // For two different files only what fits both, and no "one file only".
        assert_eq!(labels(&r.commands(&[txt.clone(), pic.clone()], On::Items)), ["Пад"]);
        // A folder: a menu in the menu, nothing of Windows itself.
        let dir = one(&d.path().to_path_buf());
        assert_eq!((labels(&dir), labels(&dir[0].sub)), (vec!["Tools"], vec!["a"]));
        assert_eq!(labels(&r.commands(&[d.path().to_path_buf()], On::Background)), ["here"]);
        // Only what was offered can be started.
        let id = &dir[0].sub[0].id;
        assert_eq!(r.command_for(id, &[d.path().to_path_buf()], On::Items).as_deref(), Some("\"D:\\T\\a.exe\" --dir \"%V\""));
        assert_eq!(r.command_for(id, &[txt.clone()], On::Items), None);
        assert_eq!(r.command_for("verb:software\\classes\\*\\shell\\secret", &[txt], On::Items), None);
    }

    #[test]
    fn extensions_of_programs_only() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.txt");
        std::fs::write(&f, "").unwrap();
        let files = [f];
        let r = Registry::from_text(REG, "");
        let h = r.handlers(&files, On::Items);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].library, "C:\\Program Files\\7-Zip\\7-zip.dll");
        let off = "[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Shell Extensions\\\\Blocked] 1\n\"{23170F69-40C1-278A-1000-000100020000}\"=\"\"\n";
        assert!(Registry::from_text(REG, off).handlers(&files, On::Items).is_empty());
    }

    #[test]
    fn the_file_takes_its_place() {
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let f = "C:\\a b & c\\%1.txt";
        assert_eq!(fill(&w(&["x.exe", "%1"]), f, "C:\\a b & c"), w(&["x.exe", f]));
        assert_eq!(fill(&w(&["x.exe", "--file=%L", "%*"]), f, ""), w(&["x.exe", &format!("--file={f}")]));
        assert_eq!(fill(&w(&["x.exe", "/dir", "%W"]), f, "C:\\d"), w(&["x.exe", "/dir", "C:\\d"]));
        assert_eq!(fill(&w(&["x.exe"]), f, ""), w(&["x.exe", f]));
        assert_eq!(fill(&w(&["x.exe", "100%%", "%1"]), f, ""), w(&["x.exe", "100%", f]));
        assert_eq!(clean_label("Add to &archive…\tCtrl+A"), "Add to archive…");
        assert_eq!(clean_label("R&&D"), "R&D");
    }
}
