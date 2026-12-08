//! Panel side of the system tray: reads what favor-tray (the StatusNotifierWatcher running as
//! the desktop user) publishes, and forwards clicks and menu choices to it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::ui::{MenuItem, TrayIcon};
use serde::Deserialize;
use slint::{Image, SharedString};

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Entry {
    pub key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tooltip: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub item_is_menu: bool,
    #[serde(default)]
    pub has_menu: bool,
}

#[derive(Deserialize)]
struct State {
    items: Vec<Entry>,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct MenuNode {
    pub id: i32,
    #[serde(default)]
    pub label: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub separator: bool,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub children: Vec<MenuNode>,
}

fn yes() -> bool {
    true
}

/// A tray menu as shown: rows plus the dbusmenu ids behind them.
pub struct BuiltMenu {
    pub items: Vec<MenuItem>,
    pub submenus: HashMap<usize, Vec<MenuItem>>,
    pub ids: Vec<i32>,
    pub sub_ids: HashMap<usize, Vec<i32>>,
}

#[derive(Default)]
pub struct Tray {
    dir: Option<PathBuf>,
    stamp: Option<SystemTime>,
    pub entries: Vec<Entry>,
    icons: HashMap<String, (Option<SystemTime>, Image)>,
}

/// `/run/user/<uid of the desktop user>/favor-tray`.
fn tray_dir() -> Option<PathBuf> {
    let name = std::env::var("FAVOR_SESSION_USER").unwrap_or_else(|_| "user".into());
    let pw = std::fs::read_to_string("/etc/passwd").ok()?;
    let uid = pw.lines().find(|l| l.split(':').next() == Some(name.as_str()))?.split(':').nth(2)?.to_string();
    Some(PathBuf::from(format!("/run/user/{uid}/favor-tray")))
}

fn menu_item(n: &MenuNode, separator_before: bool) -> MenuItem {
    MenuItem {
        title: SharedString::from(n.label.as_str()),
        icon: Image::default(),
        shortcut: SharedString::new(),
        danger: false,
        separator_before,
        enabled: n.enabled,
        has_submenu: !n.children.is_empty(),
        checked: n.checked.unwrap_or(false),
        is_tag_row: false,
        tag_mask: 0,
    }
}

/// Flattens separators into "separator before the next row"; deeper levels than one submenu
/// are folded into the submenu.
fn rows(nodes: &[MenuNode]) -> Vec<(MenuItem, &MenuNode)> {
    let mut out = vec![];
    let mut sep = false;
    for n in nodes {
        if n.separator {
            sep = !out.is_empty();
            continue;
        }
        out.push((menu_item(n, sep), n));
        sep = false;
    }
    out
}

pub fn build_menu(nodes: &[MenuNode]) -> BuiltMenu {
    let mut m = BuiltMenu { items: vec![], submenus: HashMap::new(), ids: vec![], sub_ids: HashMap::new() };
    for (i, (item, node)) in rows(nodes).into_iter().enumerate() {
        if !node.children.is_empty() {
            let sub = rows(&node.children);
            m.sub_ids.insert(i, sub.iter().map(|(_, n)| n.id).collect());
            m.submenus.insert(i, sub.into_iter().map(|(it, _)| it).collect());
        }
        m.ids.push(node.id);
        m.items.push(item);
    }
    m
}

impl Tray {
    /// New icons for the panel when favor-tray published a change (cheap stat otherwise).
    pub fn poll(&mut self) -> Option<Vec<TrayIcon>> {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        let dir = self.dir.clone()?;
        let file = dir.join("items.json");
        let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if stamp == self.stamp {
            return None;
        }
        self.stamp = stamp;
        let entries: Vec<Entry> = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<State>(&t).ok())
            .map(|s| s.items)
            .unwrap_or_default();
        self.entries = entries.into_iter().filter(|e| e.status != "Passive").collect();
        let entries = self.entries.clone();
        let icons = entries
            .iter()
            .map(|e| TrayIcon {
                key: e.key.as_str().into(),
                icon: self.icon(&e.icon),
                tooltip: if e.tooltip.is_empty() { e.title.as_str().into() } else { e.tooltip.as_str().into() },
                attention: e.status == "NeedsAttention",
            })
            .collect();
        Some(icons)
    }

    fn icon(&mut self, path: &str) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some((t, img)) = self.icons.get(path) {
            if *t == mtime {
                return img.clone();
            }
        }
        let img = Image::load_from_path(std::path::Path::new(path)).unwrap_or_default();
        self.icons.insert(path.to_string(), (mtime, img.clone()));
        img
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// One request to favor-tray; short timeouts so the compositor never waits long.
    pub fn request(&mut self, line: &str, timeout: Duration) -> Option<String> {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        let sock = self.dir.as_ref()?.join("ctl");
        send(&sock, line, timeout)
    }

    /// Fire-and-forget request (activation, clicks): never blocks the event loop.
    pub fn send_async(&mut self, line: String) {
        if self.dir.is_none() {
            self.dir = tray_dir();
        }
        if let Some(dir) = self.dir.clone() {
            std::thread::spawn(move || {
                let _ = send(&dir.join("ctl"), &line, Duration::from_secs(3));
            });
        }
    }
}

fn send(sock: &std::path::Path, line: &str, timeout: Duration) -> Option<String> {
    let mut s = UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    writeln!(s, "{line}").ok()?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).ok()?;
    Some(reply.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_with_separators_and_submenus() {
        let nodes: Vec<MenuNode> = serde_json::from_str(
            r#"[{"id":1,"label":"Open","enabled":true,"separator":false,"checked":null,"children":[]},
                {"id":2,"label":"","enabled":true,"separator":true,"checked":null,"children":[]},
                {"id":3,"label":"Status","enabled":true,"separator":false,"checked":null,"children":[
                    {"id":4,"label":"Online","enabled":true,"separator":false,"checked":true,"children":[]}]},
                {"id":5,"label":"Quit","enabled":true,"separator":false,"checked":null,"children":[]}]"#,
        )
        .unwrap();
        let m = build_menu(&nodes);
        assert_eq!(m.ids, vec![1, 3, 5]);
        assert!(m.items[1].separator_before);
        assert!(m.items[1].has_submenu);
        assert_eq!(m.sub_ids[&1], vec![4]);
        assert!(m.submenus[&1][0].checked);
    }
}
