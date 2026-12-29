//! Quick settings: the tiles of the menu in the top right corner. Everyone keeps the ones they
//! need, in their own order; the rest waits on a shelf that is seen only while editing.

/// Every tile there is, in the order of a new system. The order is also the row number of each
/// tile in the shell's model, so new tiles go to the end.
pub const TILES: [&str; 24] = [
    "wifi", "bluetooth", "modes", "dnd", "power", "night", "theme", "awake", "screenshot", "record", "airplane",
    "vpn", "keyboard", "rotate", "autolight", "torch", "hotspot", "gamebar",
    "mobile", "nfc", "dim", "invert", "correct", "onehand",
];

/// Tiles that wait on the shelf of a new system (`quick_settings_tiles_stock` without `_default`).
const SHELVED: [&str; 4] = ["dim", "invert", "correct", "onehand"];

const WIDE: &str = ":wide";
const SMALL: &str = ":small";

/// Under a finger these are large at first, the rest is only a sign (`DefaultLargeTilesRepository`).
const LARGE: [&str; 4] = ["wifi", "bluetooth", "modes", "dnd"];

/// Sections of the shelf under a finger (`TileCategory`), in their order: connections, tools, screen.
pub const SECTIONS: [&[&str]; 3] = [
    &["wifi", "bluetooth", "mobile", "airplane", "vpn", "hotspot", "nfc"],
    &["modes", "dnd", "power", "awake", "screenshot", "keyboard", "torch", "gamebar", "onehand"],
    &["night", "theme", "record", "rotate", "autolight", "dim", "invert", "correct"],
];

/// The menu as a grid: `cols` ordinary tiles in a row. `fine`, for a finger: half a tile is a cell of
/// its own, a small tile takes one and any other two, and an end of a row may stay empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub cols: u32,
    pub fine: bool,
}

impl Grid {
    pub fn cells(self) -> u32 {
        self.cols.max(2) * if self.fine { 2 } else { 1 }
    }
}

/// A tile the person keeps in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickTile {
    pub id: &'static str,
    /// Takes two columns.
    pub wide: bool,
    /// Only its sign, in the menu for a finger.
    pub small: bool,
}

impl QuickTile {
    fn new(id: &'static str) -> Self {
        QuickTile { id, wide: false, small: !LARGE.contains(&id) }
    }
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
    /// How many cells it takes.
    pub span: u32,
    pub small: bool,
    /// Its place on the shelf of a finger, where the tiles of the menu are seen as well: the
    /// section from above, the row of all sections, the cell.
    pub shelf: (u32, u32, u32),
}

/// The arrangement of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickLayout {
    pub places: Vec<QuickPlace>,
    pub rows: u32,
    pub shelf_rows: u32,
    /// Under a finger, sections of the shelf: which of [`SECTIONS`], its first row, how many rows.
    pub sections: Vec<(u32, u32, u32)>,
}

/// The tiles in the menu from the saved list. An empty list is the menu of a new system: whoever
/// never changed it also gets the tiles that updates bring.
pub fn tiles(saved: &[String]) -> Vec<QuickTile> {
    if saved.is_empty() {
        return TILES.iter().filter(|id| !SHELVED.contains(id)).map(|id| QuickTile::new(id)).collect();
    }
    let mut out: Vec<QuickTile> = Vec::new();
    for entry in saved {
        let (name, small) = entry.strip_suffix(SMALL).map_or((entry.as_str(), false), |n| (n, true));
        let (name, wide) = name.strip_suffix(WIDE).map_or((name, false), |n| (n, true));
        if let Some(id) = TILES.iter().find(|id| **id == name) {
            if !out.iter().any(|t| t.id == *id) {
                out.push(QuickTile { id, wide, small });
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
    tiles.iter().map(|t| format!("{}{}{}", t.id, if t.wide { WIDE } else { "" }, if t.small { SMALL } else { "" })).collect()
}

/// `cols` tiles in a row, a wide one counts as two. What is left empty at the end of a row goes to
/// its last tile, which becomes wide.
fn arrange(tiles: &[QuickTile], grid: Grid) -> (Vec<(u32, u32, bool)>, u32) {
    let cols = grid.cells();
    let mut out: Vec<(u32, u32, bool)> = Vec::with_capacity(tiles.len());
    let (mut row, mut col) = (0, 0);
    for t in tiles {
        let wide = if grid.fine { !t.small } else { t.wide };
        let width = if wide { 2 } else { 1 };
        if col + width > cols {
            if let Some(last) = out.last_mut().filter(|_| col < cols && !grid.fine) {
                last.2 = true;
            }
            row += 1;
            col = 0;
        }
        out.push((row, col, wide));
        col += width;
    }
    if col < cols && !grid.fine {
        if let Some(last) = out.last_mut() {
            last.2 = true;
        }
    }
    let rows = if out.is_empty() { 0 } else { row + 1 };
    (out, rows)
}

/// Places of all tiles of [`TILES`], in that order, in a menu of `cols` columns.
pub fn layout(tiles: &[QuickTile], cols: u32, available: impl Fn(&str) -> bool) -> QuickLayout {
    layout_in(tiles, Grid { cols, fine: false }, available)
}

/// The same in any grid; on the shelf every tile takes one cell.
pub fn layout_in(tiles: &[QuickTile], grid: Grid, available: impl Fn(&str) -> bool) -> QuickLayout {
    let cols = grid.cells();
    let shown: Vec<QuickTile> = tiles.iter().copied().filter(|t| available(t.id)).collect();
    let (at, rows) = arrange(&shown, grid);
    let mut shelf = 0;
    let (mut sections, mut on_shelf) = (Vec::new(), std::collections::HashMap::new());
    if grid.fine {
        let mut first = 0;
        for (kind, ids) in SECTIONS.iter().enumerate() {
            let there: Vec<&str> = ids.iter().copied().filter(|id| available(id)).collect();
            if there.is_empty() {
                continue;
            }
            for (i, id) in there.iter().enumerate() {
                on_shelf.insert(*id, (sections.len() as u32, first + i as u32 / cols, i as u32 % cols));
            }
            let rows = (there.len() as u32).div_ceil(cols);
            sections.push((kind as u32, first, rows));
            first += rows;
        }
    }
    let places = TILES
        .iter()
        .map(|id| {
            let asked_wide = !grid.fine && tiles.iter().any(|t| t.id == *id && t.wide);
            let place = on_shelf.get(id).copied().unwrap_or_default();
            if let Some(i) = shown.iter().position(|t| t.id == *id) {
                let (row, col, two) = at[i];
                let (span, small) = (if two { 2 } else { 1 }, grid.fine && !two);
                return QuickPlace { id, shown: true, available: true, row, col, wide: two && !grid.fine, asked_wide, span, small, shelf: place };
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
                row: if grid.fine { place.1 } else { n / cols },
                col: if grid.fine { place.2 } else { n % cols },
                wide: false,
                asked_wide,
                span: 1,
                small: grid.fine,
                shelf: place,
            }
        })
        .collect();
    let shelf_rows = if grid.fine { sections.iter().map(|s| s.2).sum() } else { shelf.div_ceil(cols) };
    QuickLayout { places, rows, shelf_rows, sections }
}

/// Moves a tile to the place `row`, `col` of a menu of `cols` columns, from the menu or from the shelf: the tile
/// that stands there makes room. Past the last tile it goes to the end.
pub fn place(tiles: &mut Vec<QuickTile>, id: &str, cols: u32, row: u32, col: u32, available: impl Fn(&str) -> bool) {
    place_in(tiles, id, Grid { cols, fine: false }, row, col, available)
}

pub fn place_in(tiles: &mut Vec<QuickTile>, id: &str, grid: Grid, row: u32, col: u32, available: impl Fn(&str) -> bool) {
    let Some(id) = TILES.iter().copied().find(|t| *t == id) else { return };
    let now = layout_in(tiles, grid, &available);
    let there = now
        .places
        .iter()
        .find(|p| p.shown && p.available && p.row == row && (p.col..p.col + p.span).contains(&col))
        .map(|p| p.id);
    if there == Some(id) {
        return;
    }
    let to = there.and_then(|t| tiles.iter().position(|x| x.id == t));
    let moved = match tiles.iter().position(|t| t.id == id) {
        Some(from) => tiles.remove(from),
        None => QuickTile::new(id),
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

/// A sign alone, or with its name.
pub fn toggle_small(tiles: &mut [QuickTile], id: &str) {
    if let Some(t) = tiles.iter_mut().find(|t| t.id == id) {
        t.small = !t.small;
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
        assert_eq!(t.len(), TILES.len() - SHELVED.len());
        assert!(to_saved(&t).is_empty());
        let l = layout(&t, 2, |_| true);
        assert_eq!((l.rows, l.shelf_rows), (10, 2));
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
        assert_eq!(t, vec![QuickTile { id: "dnd", wide: true, small: false }, QuickTile { id: "wifi", wide: false, small: false }]);
        assert_eq!(to_saved(&t), vec!["dnd:wide".to_string(), "wifi".into()]);
        let l = layout(&t, 2, |_| true);
        assert_eq!(at(&l, "dnd"), (true, 0, 0, true));
        assert_eq!(at(&l, "wifi"), (true, 1, 0, true));
        assert_eq!(at(&l, "bluetooth"), (false, 0, 0, false));
        assert_eq!(at(&l, "modes"), (false, 0, 1, false));
        assert_eq!(l.shelf_rows, 11);
    }

    #[test]
    fn under_a_finger_a_small_tile_takes_half() {
        let fine = Grid { cols: 2, fine: true };
        let mut t = tiles(&[]);
        let cell = |t: &[QuickTile], id: &str| {
            let l = layout_in(t, fine, |_| true);
            let p = *l.places.iter().find(|p| p.id == id).unwrap();
            (p.row, p.col, p.span)
        };
        // Four large ones, then four in a row.
        assert_eq!((cell(&t, "wifi"), cell(&t, "dnd")), ((0, 0, 2), (1, 2, 2)));
        assert_eq!((cell(&t, "power"), cell(&t, "awake"), cell(&t, "screenshot")), ((2, 0, 1), (2, 3, 1), (3, 0, 1)));
        assert_eq!(layout_in(&t, fine, |_| true).rows, 6);
        // One grows: what does not fit goes on in the next row, nothing is stretched.
        toggle_small(&mut t, "awake");
        assert_eq!((cell(&t, "theme"), cell(&t, "awake")), ((2, 2, 1), (3, 0, 2)));
        let saved = to_saved(&t);
        assert!(saved.contains(&"power:small".to_string()) && saved.contains(&"awake".to_string()));
        assert_eq!(tiles(&saved), t);
        place_in(&mut t, "torch", fine, 0, 3, |_| true);
        assert_eq!((cell(&t, "torch"), cell(&t, "bluetooth")), ((0, 2, 1), (1, 0, 2)));
        // A list saved before there were small ones stays as it was.
        assert!(tiles(&["power".to_string(), "night:wide".into()]).iter().all(|t| !t.small));
        // The shelf has everything by sections, there is a place for each tile of the menu too.
        hide(&mut t, "torch");
        assert_eq!(cell(&t, "torch"), (3, 2, 1));
        let l = layout_in(&t, fine, |id| id != "nfc");
        assert_eq!(l.sections, [(0, 0, 2), (1, 2, 3), (2, 5, 2)]);
        assert_eq!((l.shelf_rows, l.places[0].shelf, l.places[5].shelf), (7, (0, 0, 0), (2, 5, 0)));
        assert_eq!(SECTIONS.iter().map(|s| s.len()).sum::<usize>(), TILES.len());
        assert!(TILES.iter().all(|t| SECTIONS.iter().any(|s| s.contains(t))));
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
        assert_eq!(t, vec![QuickTile { id: "dnd", wide: false, small: false }]);
    }

    #[test]
    fn a_moved_tile_takes_the_place_under_the_finger() {
        for (id, row, col) in [("wifi", 2, 1), ("record", 0, 0), ("dnd", 1, 0), ("power", 5, 1)] {
            let mut t = tiles(&[]);
            place(&mut t, id, 2, row, col, |_| true);
            assert_eq!(at(&layout(&t, 2, |_| true), id), (true, row, col, false), "{id}");
            assert_eq!(t.len(), TILES.len() - SHELVED.len());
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
        assert_eq!(l.shelf_rows, 2);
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
            for p in l.places.iter().filter(|p| p.shown) {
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
