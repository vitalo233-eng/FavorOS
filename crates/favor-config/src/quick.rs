//! Quick settings: the tiles of the menu in the top right corner. Everyone keeps the ones they
//! need, in their own order; the rest waits on a shelf that is seen only while editing.

/// Every tile there is, in the order of a new system. The order is also the row number of each
/// tile in the shell's model, so new tiles go to the end.
pub const TILES: [&str; 20] = [
    "wifi", "bluetooth", "modes", "dnd", "power", "night", "theme", "awake", "screenshot", "record", "airplane",
    "vpn", "keyboard", "rotate", "autolight", "torch", "hotspot", "gamebar",
    "mobile", "nfc",
];

const WIDE: &str = ":wide";

/// A tile the person keeps in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickTile {
    pub id: &'static str,
    /// Takes two columns.
    pub wide: bool,
}

/// Where a tile stands, for every tile of [`TILES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickPlace {
    pub id: &'static str,
    /// In the menu; otherwise on the shelf, and `row` and `col` are its place there.
    pub shown: bool,
    /// This computer has what the tile switches. Without it the tile is not seen at all, but its
    /// place in the menu is kept.
    pub available: bool,
    pub row: u32,
    pub col: u32,
    /// Takes two columns: the person asked for it, or nothing stands beside it.
    pub wide: bool,
    /// The person asked for two columns.
    pub asked_wide: bool,
}

/// The arrangement of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickLayout {
    pub places: Vec<QuickPlace>,
    pub rows: u32,
    pub shelf_rows: u32,
}

/// The tiles in the menu from the saved list. An empty list is the menu of a new system: whoever
/// never changed it also gets the tiles that updates bring.
pub fn tiles(saved: &[String]) -> Vec<QuickTile> {
    if saved.is_empty() {
        return TILES.iter().map(|id| QuickTile { id, wide: false }).collect();
    }
    let mut out: Vec<QuickTile> = Vec::new();
    for entry in saved {
        let (name, wide) = match entry.strip_suffix(WIDE) {
            Some(name) => (name, true),
            None => (entry.as_str(), false),
        };
        if let Some(id) = TILES.iter().find(|id| **id == name) {
            if !out.iter().any(|t| t.id == *id) {
                out.push(QuickTile { id, wide });
            }
        }
    }
    out
}

/// The list to save. A menu without a single tile is saved as a list with an unknown name: an
/// empty list would mean the menu of a new system.
pub fn to_saved(tiles: &[QuickTile]) -> Vec<String> {
    if tiles.is_empty() {
        return vec!["none".into()];
    }
    if tiles == self::tiles(&[]) {
        return Vec::new();
    }
    tiles.iter().map(|t| format!("{}{}", t.id, if t.wide { WIDE } else { "" })).collect()
}

/// `cols` tiles in a row, a wide one counts as two. What is left empty at the end of a row goes to
/// its last tile, which becomes wide.
fn arrange(tiles: &[QuickTile], cols: u32) -> (Vec<(u32, u32, bool)>, u32) {
    let cols = cols.max(2);
    let mut out: Vec<(u32, u32, bool)> = Vec::with_capacity(tiles.len());
    let (mut row, mut col) = (0, 0);
    for t in tiles {
        let width = if t.wide { 2 } else { 1 };
        if col + width > cols {
            if let Some(last) = out.last_mut().filter(|_| col < cols) {
                last.2 = true;
            }
            row += 1;
            col = 0;
        }
        out.push((row, col, t.wide));
        col += width;
    }
    if col < cols {
        if let Some(last) = out.last_mut() {
            last.2 = true;
        }
    }
    let rows = if out.is_empty() { 0 } else { row + 1 };
    (out, rows)
}

/// Places of all tiles of [`TILES`], in that order, in a menu of `cols` columns.
pub fn layout(tiles: &[QuickTile], cols: u32, available: impl Fn(&str) -> bool) -> QuickLayout {
    let cols = cols.max(2);
    let shown: Vec<QuickTile> = tiles.iter().copied().filter(|t| available(t.id)).collect();
    let (at, rows) = arrange(&shown, cols);
    let mut shelf = 0;
    let places = TILES
        .iter()
        .map(|id| {
            let asked_wide = tiles.iter().any(|t| t.id == *id && t.wide);
            if let Some(i) = shown.iter().position(|t| t.id == *id) {
                let (row, col, wide) = at[i];
                return QuickPlace { id, shown: true, available: true, row, col, wide, asked_wide };
            }
            let kept = tiles.iter().any(|t| t.id == *id);
            let n = shelf;
            if available(id) {
                shelf += 1;
            }
            QuickPlace {
                id,
                shown: kept,
                available: available(id),
                row: n / cols,
                col: n % cols,
                wide: false,
                asked_wide,
            }
        })
        .collect();
    QuickLayout { places, rows, shelf_rows: shelf.div_ceil(cols) }
}

/// Moves a tile to the place `row`, `col` of a menu of `cols` columns, from the menu or from the shelf: the tile
/// that stands there makes room. Past the last tile it goes to the end.
pub fn place(tiles: &mut Vec<QuickTile>, id: &str, cols: u32, row: u32, col: u32, available: impl Fn(&str) -> bool) {
    let Some(id) = TILES.iter().copied().find(|t| *t == id) else { return };
    let now = layout(tiles, cols, &available);
    let there = now
        .places
        .iter()
        .find(|p| p.shown && p.available && p.row == row && (p.col == col || (p.wide && p.col + 1 == col)))
        .map(|p| p.id);
    if there == Some(id) {
        return;
    }
    let to = there.and_then(|t| tiles.iter().position(|x| x.id == t));
    let moved = match tiles.iter().position(|t| t.id == id) {
        Some(from) => tiles.remove(from),
        None => QuickTile { id, wide: false },
    };
    let to = to.unwrap_or(tiles.len()).min(tiles.len());
    tiles.insert(to, moved);
}

/// Takes a tile out of the menu.
pub fn hide(tiles: &mut Vec<QuickTile>, id: &str) {
    tiles.retain(|t| t.id != id);
}

/// Two columns or one.
pub fn toggle_wide(tiles: &mut [QuickTile], id: &str) {
    if let Some(t) = tiles.iter_mut().find(|t| t.id == id) {
        t.wide = !t.wide;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(l: &QuickLayout, id: &str) -> (bool, u32, u32, bool) {
        let p = l.places.iter().find(|p| p.id == id).unwrap();
        (p.shown, p.row, p.col, p.wide)
    }

    #[test]
    fn new_system_has_all_tiles_and_saves_nothing() {
        let t = tiles(&[]);
        assert_eq!(t.len(), TILES.len());
        assert!(to_saved(&t).is_empty());
        let l = layout(&t, 2, |_| true);
        assert_eq!((l.rows, l.shelf_rows), (10, 0));
        assert_eq!(at(&l, "modes"), (true, 1, 0, false));
        // No VPN: the last one takes the row instead of leaving a hole.
        let l = layout(&t, 2, |id| !["vpn", "keyboard", "rotate", "autolight", "torch", "hotspot", "gamebar", "mobile", "nfc"].contains(&id));
        assert_eq!(at(&l, "airplane"), (true, 5, 0, true));
        assert!(!l.places.iter().any(|p| p.id == "vpn" && p.available));
    }

    #[test]
    fn saved_list_drops_unknown_and_repeated_names() {
        let saved: Vec<String> = ["dnd:wide", "wifi", "dnd", "old-tile"].map(String::from).to_vec();
        let t = tiles(&saved);
        assert_eq!(t, vec![QuickTile { id: "dnd", wide: true }, QuickTile { id: "wifi", wide: false }]);
        assert_eq!(to_saved(&t), vec!["dnd:wide".to_string(), "wifi".into()]);
        let l = layout(&t, 2, |_| true);
        assert_eq!(at(&l, "dnd"), (true, 0, 0, true));
        assert_eq!(at(&l, "wifi"), (true, 1, 0, true));
        assert_eq!(at(&l, "bluetooth"), (false, 0, 0, false));
        assert_eq!(at(&l, "modes"), (false, 0, 1, false));
        assert_eq!(l.shelf_rows, 9);
    }

    #[test]
    fn a_menu_without_tiles_stays_empty() {
        let mut t = tiles(&[]);
        for id in TILES {
            hide(&mut t, id);
        }
        assert!(tiles(&to_saved(&t)).is_empty());
        assert_eq!(layout(&t, 2, |_| true).rows, 0);
        place(&mut t, "dnd", 2, 0, 1, |_| true);
        assert_eq!(t, vec![QuickTile { id: "dnd", wide: false }]);
    }

    #[test]
    fn a_moved_tile_takes_the_place_under_the_finger() {
        for (id, row, col) in [("wifi", 2, 1), ("record", 0, 0), ("dnd", 1, 0), ("power", 5, 1)] {
            let mut t = tiles(&[]);
            place(&mut t, id, 2, row, col, |_| true);
            assert_eq!(at(&layout(&t, 2, |_| true), id), (true, row, col, false), "{id}");
            assert_eq!(t.len(), TILES.len());
            let once = t.clone();
            place(&mut t, id, 2, row, col, |_| true);
            assert_eq!(t, once, "holding still changes nothing");
        }
        let mut t = tiles(&[]);
        place(&mut t, "wifi", 2, 10, 0, |_| true);
        assert_eq!(t.last().unwrap().id, "wifi");
    }

    #[test]
    fn a_hidden_adapter_keeps_its_place() {
        let mut t = tiles(&[]);
        let no_bt = |id: &str| id != "bluetooth";
        place(&mut t, "dnd", 2, 0, 0, no_bt);
        assert!(t.iter().any(|x| x.id == "bluetooth"));
        toggle_wide(&mut t, "dnd");
        let l = layout(&t, 2, no_bt);
        assert_eq!(at(&l, "dnd"), (true, 0, 0, true));
        assert_eq!(at(&l, "wifi"), (true, 1, 0, false));
        assert_eq!(l.shelf_rows, 0);
    }

    #[test]
    fn a_wider_menu_has_fewer_rows_without_holes_in_them() {
        let mut t = tiles(&[]);
        assert_eq!([2, 3, 4].map(|c| layout(&t, c, |_| true).rows), [10, 7, 5]);
        // Twenty in threes: the last two fill their row together.
        let l = layout(&t, 3, |_| true);
        assert_eq!(at(&l, "nfc"), (true, 6, 1, true));
        toggle_wide(&mut t, "bluetooth");
        toggle_wide(&mut t, "power");
        for cols in 2..=4 {
            let l = layout(&t, cols, |_| true);
            let mut cells = std::collections::HashMap::new();
            for p in &l.places {
                for c in p.col..p.col + if p.wide { 2 } else { 1 } {
                    assert!(c < cols, "{} leaves the menu of {cols}", p.id);
                    assert_eq!(cells.insert((p.row, c), p.id), None, "{} stands on another tile", p.id);
                }
            }
            for row in 0..l.rows - 1 {
                assert!((0..cols).all(|c| cells.contains_key(&(row, c))), "a hole in row {row} of {cols} columns");
            }
        }
        place(&mut t, "torch", 4, 0, 3, |_| true);
        assert_eq!(at(&layout(&t, 4, |_| true), "torch"), (true, 0, 3, false));
    }
}
