//! "Windows programs" in the context menu: what 7-Zip, WinRAR and other installed programs add to
//! the menu of files. The commands from the registry are there at once; shell extensions are asked
//! when the person opens this part, since they are code of the programs.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;

use favor_fileops::winmenu::{self, Item, On, Picture};
use favor_sysroot::WinSysroot;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::{FilesWindow, WinRow};

struct Menu {
    paths: Vec<PathBuf>,
    on: On,
    items: Vec<Item>,
    /// There are shell extensions, and whether they have been asked.
    extensions: bool,
    asking: bool,
    asked: bool,
    open: HashSet<String>,
    /// Of this opening of the menu: an answer for an earlier one is not shown.
    turn: u64,
}

thread_local! {
    static MENU: RefCell<Menu> = RefCell::new(Menu {
        paths: Vec::new(), on: On::Items, items: Vec::new(), extensions: false, asking: false, asked: false, open: HashSet::new(), turn: 0,
    });
}

/// Reads the registry before the first menu needs it.
pub fn warm(sys: &WinSysroot) {
    let sys = sys.clone();
    std::thread::spawn(move || {
        winmenu::Registry::of(&sys);
    });
}

fn image(p: &Picture) -> Image {
    let mut b = SharedPixelBuffer::<Rgba8Pixel>::new(p.width, p.height);
    let to = b.make_mut_bytes();
    if to.len() == p.rgba.len() {
        to.copy_from_slice(&p.rgba);
    }
    Image::from_rgba8(b)
}

const ENTRY: i32 = 0;
const GROUP: i32 = 1;
const LINE: i32 = 2;
const BUSY: i32 = 3;
const NOTHING: i32 = 4;

fn rows(items: &[Item], open: &HashSet<String>, depth: i32, out: &mut Vec<WinRow>) {
    for i in items {
        let kind = if i.is_line() { LINE } else if i.sub.is_empty() { ENTRY } else { GROUP };
        let shown = kind == GROUP && open.contains(&i.id);
        out.push(WinRow {
            id: i.id.as_str().into(),
            label: i.label.as_str().into(),
            depth,
            kind,
            open: shown,
            enabled: i.enabled,
            checked: i.checked,
            picture: i.picture.as_ref().map(image).unwrap_or_default(),
        });
        if shown {
            rows(&i.sub, open, depth + 1, out);
        }
    }
}

fn show(ui: &FilesWindow) {
    MENU.with(|m| {
        let m = m.borrow();
        let mut out = Vec::new();
        rows(&m.items, &m.open, 0, &mut out);
        let note = |kind| WinRow { kind, ..Default::default() };
        if m.asking {
            out.push(note(BUSY));
        } else if out.is_empty() {
            out.push(note(NOTHING));
        }
        ui.set_win_rows(ModelRc::new(VecModel::from(out)));
    });
}

/// The menu opens for these files.
pub fn prepare(ui: &FilesWindow, sys: &WinSysroot, paths: Vec<PathBuf>, on: On) {
    let (items, extensions) = winmenu::anything(sys, &paths, on);
    ui.set_win_menu(!items.is_empty() || extensions);
    ui.set_win_sub_open(false);
    MENU.with(|m| {
        let mut m = m.borrow_mut();
        let turn = m.turn + 1;
        *m = Menu { paths, on, items, extensions, asking: false, asked: false, open: HashSet::new(), turn };
    });
    show(ui);
}

/// The person opened the part of Windows programs.
pub fn opened(ui: &FilesWindow) {
    let ask = MENU.with(|m| {
        let mut m = m.borrow_mut();
        if !m.extensions || m.asked {
            return None;
        }
        (m.asked, m.asking) = (true, true);
        Some((m.paths.clone(), m.on, m.turn))
    });
    show(ui);
    let Some((paths, on, turn)) = ask else { return };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let found = winmenu::ask_handlers(&paths, on);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let ours = MENU.with(|m| {
                let mut m = m.borrow_mut();
                if m.turn != turn {
                    return false;
                }
                m.asking = false;
                add(&mut m.items, found);
                true
            });
            if ours {
                show(&ui);
            }
        });
    });
}

/// The extensions come after the commands, with a line between.
fn add(items: &mut Vec<Item>, found: Vec<Item>) {
    if !items.is_empty() && !found.is_empty() {
        items.push(Item::default());
    }
    items.extend(found);
}

fn find<'a>(items: &'a [Item], id: &str) -> Option<&'a Item> {
    items.iter().find_map(|i| if i.id == id { Some(i) } else { find(&i.sub, id) })
}

/// A click. `true`: the entry was started and the menu closes.
pub fn clicked(ui: &FilesWindow, id: &str) -> bool {
    let start = MENU.with(|m| {
        let mut m = m.borrow_mut();
        match find(&m.items, id) {
            Some(i) if !i.sub.is_empty() => {
                let id = i.id.clone();
                if !m.open.remove(&id) {
                    m.open.insert(id);
                }
                None
            }
            Some(i) if i.enabled && !i.is_line() => Some((i.id.clone(), m.paths.clone(), m.on)),
            _ => None,
        }
    });
    let Some((id, paths, on)) = start else {
        show(ui);
        return false;
    };
    if let Err(e) = winmenu::run(&id, &paths, on) {
        ui.set_error(e.to_string().into());
    }
    true
}

#[cfg(test)]
pub fn set_for_test(ui: &FilesWindow, items: Vec<Item>, asking: bool, open: &[&str]) {
    MENU.with(|m| {
        let mut m = m.borrow_mut();
        m.items = items;
        (m.asked, m.asking) = (true, asking);
        m.open = open.iter().map(|s| s.to_string()).collect();
    });
    ui.set_win_menu(true);
    ui.set_win_sub_open(true);
    show(ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_inside_menus() {
        let entry = |id: &str, sub: Vec<Item>| Item { id: id.into(), label: id.into(), enabled: true, sub, ..Default::default() };
        let mut items = vec![entry("edit", vec![])];
        add(&mut items, vec![entry("zip", vec![entry("a", vec![]), Item::default(), entry("more", vec![entry("b", vec![])])])]);
        let see = |open: &[&str]| {
            let mut out = Vec::new();
            rows(&items, &open.iter().map(|s| s.to_string()).collect(), 0, &mut out);
            out.iter().map(|r| (r.label.to_string(), r.depth, r.kind)).collect::<Vec<_>>()
        };
        let row = |s: &str, d, k| (s.to_string(), d, k);
        assert_eq!(see(&[]), [row("edit", 0, ENTRY), row("", 0, LINE), row("zip", 0, GROUP)]);
        assert_eq!(see(&["zip"])[3..], [row("a", 1, ENTRY), row("", 1, LINE), row("more", 1, GROUP)]);
        assert_eq!(see(&["zip", "more"]).last().unwrap(), &row("b", 2, ENTRY));
        assert_eq!(find(&items, "b").unwrap().label, "b");
    }
}
