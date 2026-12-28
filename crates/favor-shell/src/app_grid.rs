//! Applications grid model: alphabetical or custom order, GNOME-style app folders, and the
//! edits made by dragging (reorder, make folder, add to / take out of a folder). The layout
//! lives in `favor_config::Apps` and survives reboots; apps that are no longer installed drop
//! out of the order and the folders automatically.

use crate::apps::App;
use favor_config::{AppFolder, Apps};

pub const FOLDER_PREFIX: &str = "folder:";

/// One cell of the grid.
#[derive(Debug, Clone, PartialEq)]
pub enum GridItem {
    App(App),
    Folder { name: String, apps: Vec<App> },
}

impl GridItem {
    /// Stable key used in `Apps.order`.
    pub fn key(&self) -> String {
        match self {
            GridItem::App(a) => a.id.clone(),
            GridItem::Folder { name, .. } => format!("{FOLDER_PREFIX}{name}"),
        }
    }
    pub fn title(&self) -> &str {
        match self {
            GridItem::App(a) => &a.name,
            GridItem::Folder { name, .. } => name,
        }
    }
}

fn by_id<'a>(catalog: &'a [App], id: &str) -> Option<&'a App> {
    catalog.iter().find(|a| a.id == id)
}

/// Drops uninstalled apps, empty/one-app folders and duplicates; keeps everything else.
pub fn normalize(cfg: &mut Apps, catalog: &[App]) {
    let places = cfg.order.iter_mut().chain(cfg.folders.iter_mut().flat_map(|f| f.apps.iter_mut())).chain(cfg.seen.iter_mut());
    for id in places {
        if let Some(to) = crate::apps::moved_to(catalog, id) {
            *id = to.to_string();
        }
    }
    let installed = |id: &str| catalog.iter().any(|a| a.id == id);
    let mut used = std::collections::HashSet::new();
    for f in &mut cfg.folders {
        f.apps.retain(|id| installed(id) && used.insert(id.clone()));
    }
    // A folder with a single app dissolves into that app.
    let mut freed = Vec::new();
    cfg.folders.retain(|f| {
        if f.apps.len() <= 1 {
            freed.extend(f.apps.iter().cloned());
            false
        } else {
            true
        }
    });
    for id in &freed {
        used.remove(id);
    }
    let folder_names: Vec<String> = cfg.folders.iter().map(|f| f.name.clone()).collect();
    let mut seen_keys = std::collections::HashSet::new();
    cfg.order.retain(|k| {
        let ok = match k.strip_prefix(FOLDER_PREFIX) {
            Some(n) => folder_names.iter().any(|f| f == n),
            None => installed(k) && !used.contains(k),
        };
        ok && seen_keys.insert(k.clone())
    });
    for f in &cfg.folders {
        let k = format!("{FOLDER_PREFIX}{}", f.name);
        if !cfg.order.contains(&k) {
            cfg.order.push(k);
        }
    }
    for id in freed {
        if !cfg.order.contains(&id) {
            cfg.order.push(id);
        }
    }
}

/// Grid items for display. Alphabetical mode sorts folders and apps together by title; custom
/// mode follows `order` and appends new apps at the end.
pub fn build(cfg: &Apps, catalog: &[App]) -> Vec<GridItem> {
    let in_folder = |id: &str| cfg.folders.iter().any(|f| f.apps.iter().any(|a| a == id));
    let folder_item = |f: &AppFolder| GridItem::Folder {
        name: f.name.clone(),
        apps: f.apps.iter().filter_map(|id| by_id(catalog, id).cloned()).collect(),
    };
    let mut items: Vec<GridItem> = Vec::new();
    if cfg.custom_order {
        for k in &cfg.order {
            match k.strip_prefix(FOLDER_PREFIX) {
                Some(n) => {
                    if let Some(f) = cfg.folders.iter().find(|f| f.name == n) {
                        items.push(folder_item(f));
                    }
                }
                None => {
                    if let Some(a) = by_id(catalog, k) {
                        if !in_folder(k) {
                            items.push(GridItem::App(a.clone()));
                        }
                    }
                }
            }
        }
        for f in &cfg.folders {
            if !items.iter().any(|i| i.key() == format!("{FOLDER_PREFIX}{}", f.name)) {
                items.push(folder_item(f));
            }
        }
        for a in catalog {
            if !in_folder(&a.id) && !items.iter().any(|i| i.key() == a.id) {
                items.push(GridItem::App(a.clone()));
            }
        }
    } else {
        items.extend(cfg.folders.iter().map(folder_item));
        items.extend(catalog.iter().filter(|a| !in_folder(&a.id)).cloned().map(GridItem::App));
        items.sort_by_key(|i| i.title().to_lowercase());
    }
    items
}

/// Switches to custom order, seeded from what is currently shown.
fn ensure_custom(cfg: &mut Apps, catalog: &[App]) {
    if !cfg.custom_order {
        cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
        cfg.custom_order = true;
    }
}

/// Computes the visual grid slot for each item `0..count` during drag/reorder.
///
/// - `dragged`: index of the item lifted from this grid (`None` when dragging into this grid
///   from a folder or when idle).
/// - `drop_slot`: target gap slot opened between tiles (`None` keeps the hole at `dragged`,
///   or leaves every tile in its resting index when idle).
pub fn display_slots(count: usize, dragged: Option<usize>, drop_slot: Option<usize>) -> Vec<usize> {
    let mut slots = vec![0; count];
    let dragged = dragged.filter(|&d| d < count);
    let max_slot = if dragged.is_some() {
        count.saturating_sub(1)
    } else {
        count
    };
    let gap = drop_slot.map(|s| s.min(max_slot));

    let mut next = 0;
    for (i, slot) in slots.iter_mut().enumerate() {
        if Some(i) == dragged {
            *slot = gap.unwrap_or(i);
            continue;
        }
        if let Some(s) = gap {
            if next == s {
                next += 1;
            }
        } else if let Some(d) = dragged {
            if next == d {
                next += 1;
            }
        }
        *slot = next;
        next += 1;
    }
    slots
}

/// Moves grid item `from` to position `to` (indices in the displayed grid).
pub fn reorder(cfg: &mut Apps, catalog: &[App], from: usize, to: usize) {
    ensure_custom(cfg, catalog);
    cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
    if from >= cfg.order.len() {
        return;
    }
    let k = cfg.order.remove(from);
    let to = to.min(cfg.order.len());
    cfg.order.insert(to, k);
}

fn unique_folder_name(cfg: &Apps, base: &str) -> String {
    if !cfg.folders.iter().any(|f| f.name == base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} {n}")).find(|n| !cfg.folders.iter().any(|f| &f.name == n)).unwrap_or_default()
}

/// Drops app `dragged` onto app `target`: a new folder takes the target's place.
pub fn make_folder(cfg: &mut Apps, catalog: &[App], dragged: &str, target: &str, name: &str) -> String {
    ensure_custom(cfg, catalog);
    cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
    take_out(cfg, dragged);
    let name = unique_folder_name(cfg, name);
    let pos = cfg.order.iter().position(|k| k == target).unwrap_or(cfg.order.len());
    cfg.order.retain(|k| k != target && k != dragged);
    cfg.order.insert(pos.min(cfg.order.len()), format!("{FOLDER_PREFIX}{name}"));
    cfg.folders.push(AppFolder { name: name.clone(), apps: vec![target.to_string(), dragged.to_string()] });
    normalize(cfg, catalog);
    name
}

/// Removes `id` from whatever folder holds it (no-op otherwise).
fn take_out(cfg: &mut Apps, id: &str) {
    for f in &mut cfg.folders {
        f.apps.retain(|a| a != id);
    }
}

/// Adds app `id` to folder `name` (from the grid or another folder).
pub fn add_to_folder(cfg: &mut Apps, catalog: &[App], id: &str, name: &str) {
    ensure_custom(cfg, catalog);
    cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
    take_out(cfg, id);
    if let Some(f) = cfg.folders.iter_mut().find(|f| f.name == name) {
        f.apps.push(id.to_string());
    }
    cfg.order.retain(|k| k != id);
    normalize(cfg, catalog);
}

/// Creates a new folder holding just `id` (from the context menu «New folder»); it shows up once
/// a second app joins — until then the app stays where it is.
pub fn new_folder_with(cfg: &mut Apps, catalog: &[App], id: &str, name: &str) -> String {
    ensure_custom(cfg, catalog);
    cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
    let name = unique_folder_name(cfg, name);
    take_out(cfg, id);
    let pos = cfg.order.iter().position(|k| k == id).unwrap_or(cfg.order.len());
    cfg.order.retain(|k| k != id);
    cfg.order.insert(pos.min(cfg.order.len()), format!("{FOLDER_PREFIX}{name}"));
    cfg.folders.push(AppFolder { name: name.clone(), apps: vec![id.to_string()] });
    name
}

/// Takes app `id` out of its folder and places it at grid position `at` (end if `None`).
pub fn remove_from_folder(cfg: &mut Apps, catalog: &[App], id: &str, at: Option<usize>) {
    ensure_custom(cfg, catalog);
    cfg.order = build(cfg, catalog).iter().map(GridItem::key).collect();
    take_out(cfg, id);
    cfg.order.retain(|k| k != id);
    let at = at.unwrap_or(cfg.order.len()).min(cfg.order.len());
    cfg.order.insert(at, id.to_string());
    normalize(cfg, catalog);
}

/// Reorders apps inside a folder.
pub fn reorder_in_folder(cfg: &mut Apps, name: &str, from: usize, to: usize) {
    if let Some(f) = cfg.folders.iter_mut().find(|f| f.name == name) {
        if from < f.apps.len() {
            let a = f.apps.remove(from);
            let to = to.min(f.apps.len());
            f.apps.insert(to, a);
        }
    }
}

pub fn rename_folder(cfg: &mut Apps, old: &str, new: &str) -> bool {
    let new = new.trim();
    if new.is_empty() || new == old || cfg.folders.iter().any(|f| f.name == new) {
        return false;
    }
    let Some(f) = cfg.folders.iter_mut().find(|f| f.name == old) else { return false };
    f.name = new.to_string();
    let (ok, nk) = (format!("{FOLDER_PREFIX}{old}"), format!("{FOLDER_PREFIX}{new}"));
    for k in &mut cfg.order {
        if *k == ok {
            *k = nk.clone();
        }
    }
    true
}

/// Name of the folder that holds `id`.
pub fn folder_of<'a>(cfg: &'a Apps, id: &str) -> Option<&'a str> {
    cfg.folders.iter().find(|f| f.apps.iter().any(|a| a == id)).map(|f| f.name.as_str())
}

/// Marks newly installed apps: on first use every current app counts as seen.
pub fn update_seen(cfg: &mut Apps, catalog: &[App]) -> bool {
    if cfg.seen.is_empty() {
        cfg.seen = catalog.iter().map(|a| a.id.clone()).collect();
        return true;
    }
    false
}

pub fn is_new(cfg: &Apps, id: &str) -> bool {
    !cfg.seen.is_empty() && !cfg.seen.iter().any(|s| s == id)
}

pub fn mark_seen(cfg: &mut Apps, id: &str) -> bool {
    if cfg.seen.iter().any(|s| s == id) {
        false
    } else {
        cfg.seen.push(id.to_string());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> App {
        App { id: id.into(), name: name.into(), ..Default::default() }
    }

    fn catalog() -> Vec<App> {
        vec![app("calc", "Calculator"), app("files", "Files"), app("term", "Terminal"), app("zoom", "Zoom"), app("ed", "Editor")]
    }

    fn keys(items: &[GridItem]) -> Vec<String> {
        items.iter().map(GridItem::key).collect()
    }

    #[test]
    fn alphabetical_by_default_with_folders_mixed_in() {
        let mut cfg = Apps::default();
        cfg.folders.push(AppFolder { name: "Dev".into(), apps: vec!["term".into(), "ed".into()] });
        let items = build(&cfg, &catalog());
        assert_eq!(keys(&items), vec!["calc", "folder:Dev", "files", "zoom"]);
        match &items[1] {
            GridItem::Folder { apps, .. } => assert_eq!(apps.len(), 2),
            _ => panic!(),
        }
    }

    #[test]
    fn reorder_switches_to_custom_and_new_apps_go_last() {
        let mut cfg = Apps::default();
        let cat = catalog();
        reorder(&mut cfg, &cat, 0, 3); // Calculator after Terminal
        assert!(cfg.custom_order);
        assert_eq!(keys(&build(&cfg, &cat)), vec!["ed", "files", "term", "calc", "zoom"]);
        let mut cat2 = cat.clone();
        cat2.push(app("aaa", "Aardvark"));
        assert_eq!(keys(&build(&cfg, &cat2)).last().unwrap(), "aaa");
    }

    #[test]
    fn make_folder_takes_target_place_and_dissolves_when_one_left() {
        let mut cfg = Apps::default();
        let cat = catalog();
        let name = make_folder(&mut cfg, &cat, "zoom", "files", "Folder");
        assert_eq!(name, "Folder");
        let items = build(&cfg, &cat);
        assert_eq!(keys(&items), vec!["calc", "ed", "folder:Folder", "term"]);
        add_to_folder(&mut cfg, &cat, "calc", "Folder");
        assert_eq!(cfg.folders[0].apps, vec!["files", "zoom", "calc"]);
        remove_from_folder(&mut cfg, &cat, "files", Some(0));
        remove_from_folder(&mut cfg, &cat, "zoom", None);
        // Only «calc» left → the folder dissolves, calc returns to the grid.
        assert!(cfg.folders.is_empty());
        let k = keys(&build(&cfg, &cat));
        assert_eq!(k.len(), 5);
        assert_eq!(k[0], "files");
        assert!(k.contains(&"calc".to_string()));
        // A second folder with the same base name gets a suffix.
        make_folder(&mut cfg, &cat, "ed", "term", "Folder");
        let n2 = make_folder(&mut cfg, &cat, "calc", "zoom", "Folder");
        assert_eq!(n2, "Folder 2");
    }

    #[test]
    fn uninstalled_apps_and_stale_keys_are_dropped() {
        let mut cfg = Apps { custom_order: true, order: vec!["gone".into(), "files".into(), "folder:X".into(), "files".into()], ..Default::default() };
        cfg.folders.push(AppFolder { name: "X".into(), apps: vec!["gone".into(), "term".into(), "ed".into()] });
        normalize(&mut cfg, &catalog());
        assert_eq!(cfg.order, vec!["files", "folder:X"]);
        assert_eq!(cfg.folders[0].apps, vec!["term", "ed"]);
    }

    #[test]
    fn rename_and_reorder_inside_folder() {
        let mut cfg = Apps::default();
        let cat = catalog();
        make_folder(&mut cfg, &cat, "zoom", "files", "A");
        assert!(rename_folder(&mut cfg, "A", "Office"));
        assert!(!rename_folder(&mut cfg, "Office", " "));
        assert!(cfg.order.contains(&"folder:Office".to_string()));
        reorder_in_folder(&mut cfg, "Office", 0, 1);
        assert_eq!(cfg.folders[0].apps, vec!["zoom", "files"]);
        assert_eq!(folder_of(&cfg, "files"), Some("Office"));
    }

    #[test]
    fn toml_roundtrip_and_seen() {
        let mut s = favor_config::Settings::default();
        let cat = catalog();
        make_folder(&mut s.apps, &cat, "zoom", "files", "Media");
        assert!(update_seen(&mut s.apps, &cat));
        assert!(!is_new(&s.apps, "files"));
        assert!(is_new(&s.apps, "brand-new"));
        assert!(mark_seen(&mut s.apps, "brand-new"));
        let back = favor_config::Settings::from_toml(&s.to_toml());
        assert_eq!(back.apps, s.apps);
    }

    #[test]
    fn display_slots_shifts_neighbours_across_rows_and_external_inserts() {
        // Idle: identity mapping.
        assert_eq!(display_slots(0, None, None), Vec::<usize>::new());
        assert_eq!(display_slots(5, None, None), vec![0, 1, 2, 3, 4]);

        // Lifted without gap: keeps the hole at the dragged item's origin.
        assert_eq!(display_slots(5, Some(2), None), vec![0, 1, 2, 3, 4]);

        // Drag forward (0 -> 3): items 1..=3 shift left by 1, item 4 stays put.
        assert_eq!(display_slots(5, Some(0), Some(3)), vec![3, 0, 1, 2, 4]);

        // Drag backward (4 -> 1): items 1..=3 shift right by 1, item 0 stays put.
        assert_eq!(display_slots(5, Some(4), Some(1)), vec![0, 2, 3, 4, 1]);

        // Drag across a 7-column row boundary (item 8 in row 1 -> slot 5 in row 0):
        // item 6 at end of row 0 wraps cleanly to slot 7 (start of row 1).
        assert_eq!(
            display_slots(10, Some(8), Some(5)),
            vec![0, 1, 2, 3, 4, 6, 7, 8, 5, 9]
        );

        // Out-of-bounds drop slot clamps to the last valid slot.
        assert_eq!(display_slots(4, Some(0), Some(99)), vec![3, 0, 1, 2]);

        // Dragging an app out of a folder into the main grid opens a gap without hiding any grid item.
        assert_eq!(display_slots(4, None, Some(1)), vec![0, 2, 3, 4]);
        assert_eq!(display_slots(4, None, Some(4)), vec![0, 1, 2, 3]);
    }
}
