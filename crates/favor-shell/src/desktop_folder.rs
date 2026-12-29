//! A folder of programs opened on the desktop, for a finger.
//!
//! Ported from Launcher3 of Android 17 (`Folder`, `FolderPagedView`, `FolderGridOrganizer`,
//! `FolderAnimationManager`),
//! Copyright The Android Open Source Project, Apache License 2.0.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::desktop::{DesktopEntry, RectF};
use crate::desktop_pages::Pages;
use crate::desktop_room::{Glide, STEP_ASIDE};

const OPENS: f32 = 0.3;
const CLOSES: f32 = 0.2;
const PAD: f32 = 16.0;
/// The name under the programs.
pub const FOOTER: f32 = 56.0;
const MOST: usize = 4;
/// `config_pageSnapAnimationDuration`
pub const TURNS: Duration = Duration::from_millis(750);
/// Carried this long outside, the program leaves and the folder closes.
pub const LEAVES_AFTER: Duration = Duration::from_millis(400);
/// Held this long over another place, the others move.
const REORDER_AFTER: Duration = Duration::from_millis(250);
/// Held this near to a side, in cells, the program turns the page (`ICON_OVERSCROLL_WIDTH_FACTOR`).
const AT_SIDE: f32 = 0.45;
/// The picture of an icon starts this far down in its cell.
pub const ICON_TOP: f32 = 7.0;

/// What a finger pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum On {
    Program(usize),
    Name,
    Panel,
    Beside,
}

/// The program under the finger: how it lies in the hand, and since when it is where it is.
#[derive(Debug, Clone, Copy)]
pub struct Held {
    pub index: usize,
    pub grab: (f32, f32),
    pub out: Option<Instant>,
    over: Option<(usize, Instant)>,
}

#[derive(Debug)]
pub struct OpenFolder {
    pub path: PathBuf,
    pub name: String,
    pub apps: Vec<DesktopEntry>,
    glides: Vec<Option<Glide>>,
    since: Instant,
    from: f32,
    pub closing: bool,
    pub pressed: Option<(On, f32, f32)>,
    pub held: Option<Held>,
    pub at: (f32, f32),
    /// The order was changed and is to be kept.
    pub changed: bool,
    pub pages: Pages,
}

/// The sizes an open folder is laid out with.
#[derive(Debug, Clone, Copy)]
pub struct Room {
    /// The picture of the folder on the desktop.
    pub icon: RectF,
    /// Where the open folder may stand.
    pub area: RectF,
    pub cell: (f32, f32),
}

/// Columns and rows for `n` programs (`FolderGridOrganizer.calculateGridSize`).
pub fn grid(n: usize, max: (usize, usize)) -> (usize, usize) {
    let (mut x, mut y) = (0, 0);
    if n >= max.0 * max.1 {
        return max;
    }
    loop {
        let old = (x, y);
        if x * y < n {
            if (x <= y || y == max.1) && x < max.0 {
                x += 1;
            } else if y < max.1 {
                y += 1;
            }
            y = y.max(1);
        } else if y > 0 && (y - 1) * x >= n && y >= x {
            y -= 1;
        } else if x > 0 && (x - 1) * y >= n {
            x -= 1;
        }
        if old == (x, y) {
            return (x.max(1), y.max(1));
        }
    }
}

impl Room {
    /// The most columns and rows; what does not fit goes on other pages.
    fn max(&self) -> (usize, usize) {
        let x = ((self.area.w - 2.0 * PAD) / self.cell.0).floor().max(1.0) as usize;
        let y = ((self.area.h - PAD - FOOTER) / self.cell.1).floor().max(1.0) as usize;
        (x.min(MOST), y.min(MOST))
    }

    fn per_page(&self) -> usize {
        let (x, y) = self.max();
        x * y
    }

    pub fn pages(&self, n: usize) -> u32 {
        n.div_ceil(self.per_page()).max(1) as u32
    }

    fn grid(&self, n: usize) -> (usize, usize) {
        grid(n, self.max())
    }

    /// The open folder: its middle over that of the icon, moved into the free area.
    pub fn panel(&self, n: usize) -> RectF {
        let (x, y) = self.grid(n);
        let (w, h) = (x as f32 * self.cell.0 + 2.0 * PAD, y as f32 * self.cell.1 + PAD + FOOTER);
        let (cx, cy) = self.icon.center();
        let fit = |at: f32, lo: f32, hi: f32| at.min(hi).max(lo);
        RectF::new(
            fit(cx - w / 2.0, self.area.x, self.area.right() - w),
            fit(cy - h / 2.0, self.area.y, self.area.bottom() - h),
            w,
            h,
        )
    }

    /// The cell of program `i` when its page is shown.
    pub fn cell_of(&self, i: usize, n: usize) -> RectF {
        let (panel, cols) = (self.panel(n), self.grid(n).0);
        let (cw, ch) = self.cell;
        let i = i % self.per_page();
        RectF::new(panel.x + PAD + (i % cols) as f32 * cw, panel.y + PAD + (i / cols) as f32 * ch, cw, ch)
    }

    /// The place of picture `i` on the closed folder; the rest lie in its middle.
    fn mini(&self, i: usize) -> RectF {
        let pad = self.icon.w * 0.1;
        let size = (self.icon.w - 3.0 * pad) / 2.0;
        if i >= 4 {
            let (cx, cy) = self.icon.center();
            return RectF::new(cx - size / 2.0, cy - size / 2.0, size, size);
        }
        RectF::new(
            self.icon.x + pad + (i % 2) as f32 * (size + pad),
            self.icon.y + pad + (i / 2) as f32 * (size + pad),
            size,
            size,
        )
    }
}

fn mix(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

fn mix_rect(a: RectF, b: RectF, k: f32) -> RectF {
    RectF::new(mix(a.x, b.x, k), mix(a.y, b.y, k), mix(a.w, b.w, k), mix(a.h, b.h, k))
}

impl OpenFolder {
    pub fn new(path: PathBuf, name: String, apps: Vec<DesktopEntry>, now: Instant) -> Self {
        let glides = vec![None; apps.len()];
        Self { path, name, apps, glides, since: now, from: 0.0, closing: false, pressed: None, held: None, at: (0.0, 0.0), changed: false, pages: Pages::default() }
    }

    /// How far it is open, 0 to 1.
    pub fn open(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        if self.closing {
            let t = (t / CLOSES).min(1.0);
            self.from * (1.0 - t * t * (3.0 - 2.0 * t))
        } else {
            let t = (t / OPENS).min(1.0);
            mix(self.from, 1.0, 1.0 - (1.0 - t).powi(4))
        }
    }

    pub fn close(&mut self, now: Instant) {
        if !self.closing {
            self.from = self.open(now);
            (self.since, self.closing) = (now, true);
        }
        (self.pressed, self.held) = (None, None);
    }

    pub fn is_closed(&self, now: Instant) -> bool {
        self.closing && now.saturating_duration_since(self.since).as_secs_f32() >= CLOSES
    }

    pub fn moves(&self, now: Instant) -> bool {
        let takes = if self.closing { CLOSES } else { OPENS };
        now.saturating_duration_since(self.since).as_secs_f32() < takes
            || self.closing
            || self.held.is_some_and(|h| h.out.is_some() || h.over.is_some())
            || self.glides.iter().any(Option::is_some)
            || self.pages.moves()
    }

    /// The cell of program `i` now, on whichever page.
    pub fn cell(&self, i: usize, room: &Room) -> RectF {
        let n = self.apps.len();
        let c = room.cell_of(i, n);
        let away = (i / room.per_page()) as f32 - self.pages.page as f32;
        RectF { x: c.x + away * room.panel(n).w + self.pages.x(), ..c }
    }

    /// Program `i` is on the page that is shown or on one beside it.
    pub fn is_near(&self, i: usize, room: &Room) -> bool {
        (i / room.per_page()).abs_diff(self.pages.page as usize) <= 1
    }

    pub fn page_count(&self, room: &Room) -> u32 {
        room.pages(self.apps.len())
    }

    /// Which page is seen, also between two.
    pub fn page_at(&self, room: &Room) -> f32 {
        let last = self.page_count(room) as f32 - 1.0;
        (self.pages.page as f32 - self.pages.x() / room.panel(self.apps.len()).w).clamp(0.0, last)
    }

    pub fn go_to(&mut self, to: u32, takes: Option<Duration>, room: &Room, now: Instant) {
        let w = room.panel(self.apps.len()).w;
        let by = (to as f32 - self.pages.page as f32) * w;
        for g in self.glides.iter_mut().flatten() {
            g.from.0 -= by;
        }
        self.pages.go(to, w, takes, now);
    }

    /// The place on the shown page a held program is over (`Folder.getTargetRank`).
    fn place_at(&self, room: &Room, x: f32, y: f32) -> usize {
        let n = self.apps.len();
        let (panel, (cols, rows)) = (room.panel(n), room.grid(n));
        let part = |at: f32, cell: f32, most: usize| ((at / cell).max(0.0) as usize).min(most - 1);
        let col = part(x - panel.x - PAD, room.cell.0, cols);
        let row = part(y - panel.y - PAD, room.cell.1, rows);
        (self.pages.page as usize * room.per_page() + row * cols + col).min(n.saturating_sub(1))
    }

    pub fn hit(&self, room: &Room, x: f32, y: f32) -> On {
        let n = self.apps.len();
        let panel = room.panel(n);
        if !panel.contains(x, y) {
            return On::Beside;
        }
        if y >= panel.bottom() - FOOTER {
            return On::Name;
        }
        (0..n).find(|i| self.cell(*i, room).contains(x, y)).map_or(On::Panel, On::Program)
    }

    /// The panel now, and how round it is.
    pub fn shape(&self, room: &Room, now: Instant) -> (RectF, f32) {
        let k = self.open(now);
        let panel = mix_rect(room.icon, room.panel(self.apps.len()), k);
        (panel, mix(room.icon.w * 0.26, 28.0, k))
    }

    /// The picture of program `i` now, `size` large when open.
    pub fn picture(&self, i: usize, room: &Room, size: f32, now: Instant) -> RectF {
        if let Some(h) = self.held.filter(|h| h.index == i) {
            return RectF::new(self.at.0 - h.grab.0 + (room.cell.0 - size) / 2.0, self.at.1 - h.grab.1 + ICON_TOP, size, size);
        }
        let c = self.cell(i, room);
        let (x, y) = self.glides[i].map_or((c.x, c.y), |g| g.at((c.x, c.y), now));
        let there = RectF::new(x + (c.w - size) / 2.0, y + ICON_TOP, size, size);
        mix_rect(room.mini(i), there, self.open(now))
    }

    /// The finger takes program `i`.
    pub fn take(&mut self, i: usize, room: &Room, x: f32, y: f32) {
        let c = self.cell(i, room);
        self.held = Some(Held { index: i, grab: (x - c.x, y - c.y), out: None, over: None });
    }

    pub fn carry(&mut self, room: &Room, x: f32, y: f32, now: Instant) {
        self.at = (x, y);
        let hit = self.hit(room, x, y);
        let (panel, side) = (room.panel(self.apps.len()), room.cell.0 * AT_SIDE);
        let to = self.place_at(room, x, y);
        let dir = match hit {
            On::Beside => 0,
            _ if x < panel.x + side && self.pages.page > 0 => -1,
            _ if x > panel.right() - side && self.pages.page + 1 < self.page_count(room) => 1,
            _ => 0,
        };
        let turns = self.pages.is_turning();
        self.pages.held_at(if turns { 0 } else { dir }, now);
        let Some(h) = self.held.as_mut() else { return };
        h.out = if hit == On::Beside { h.out.or(Some(now)) } else { None };
        h.over = match hit {
            On::Program(_) | On::Panel if to != h.index && dir == 0 && !turns => {
                Some(h.over.filter(|(o, _)| *o == to).unwrap_or((to, now)))
            }
            _ => None,
        };
    }

    pub fn leaves(&self, now: Instant) -> bool {
        self.held.and_then(|h| h.out).is_some_and(|t| now.saturating_duration_since(t) >= LEAVES_AFTER)
    }

    pub fn tick(&mut self, room: &Room, now: Instant) {
        for g in &mut self.glides {
            g.take_if(|g| g.is_over(now));
        }
        if let Some(dir) = self.pages.tick(now) {
            let to = self.pages.page.checked_add_signed(dir).filter(|to| *to < self.page_count(room));
            if let Some(to) = to.filter(|_| self.held.is_some()) {
                self.go_to(to, Some(TURNS), room, now);
            }
        }
        let Some(h) = self.held else { return };
        let Some((to, _)) = h.over.filter(|(_, t)| now.saturating_duration_since(*t) >= REORDER_AFTER) else { return };
        self.reorder(h.index, to, room, now);
        if let Some(h) = self.held.as_mut() {
            (h.index, h.over) = (to, None);
        }
    }

    fn reorder(&mut self, from: usize, to: usize, room: &Room, now: Instant) {
        let place = |i: usize, g: &Option<Glide>| {
            let c = self.cell(i, room);
            g.map_or((c.x, c.y), |g| g.at((c.x, c.y), now))
        };
        let mut seen: Vec<_> = self.glides.iter().enumerate().map(|(i, g)| place(i, g)).collect();
        let app = self.apps.remove(from);
        self.apps.insert(to, app);
        let s = seen.remove(from);
        seen.insert(to, s);
        for (i, from) in seen.into_iter().enumerate() {
            let c = self.cell(i, room);
            let far = (c.x - from.0).hypot(c.y - from.1) >= 0.5;
            self.glides[i] = far.then_some(Glide { from, since: now, takes: STEP_ASIDE, drop: false });
        }
        self.changed = true;
    }

    /// The finger lets go of it inside: it goes to its place.
    pub fn put_down(&mut self, room: &Room, now: Instant) {
        self.pages.held_at(0, now);
        // Its own place is on another page: it stays on this one.
        if let Some(h) = self.held.filter(|h| h.index / room.per_page() != self.pages.page as usize) {
            let to = self.place_at(room, self.at.0, self.at.1);
            self.reorder(h.index, to, room, now);
            self.held = Some(Held { index: to, ..h });
        }
        if let Some(h) = self.held.take() {
            let from = (self.at.0 - h.grab.0, self.at.1 - h.grab.1);
            self.glides[h.index] = Some(Glide { from, since: now, takes: STEP_ASIDE * 2, drop: true });
        }
    }

    /// What is in the folder now.
    pub fn set_apps(&mut self, apps: Vec<DesktopEntry>, room: Option<Room>) {
        if self.apps.iter().map(|a| &a.path).ne(apps.iter().map(|a| &a.path)) {
            (self.held, self.pressed) = (None, None);
            self.glides = vec![None; apps.len()];
        }
        self.apps = apps;
        if let Some(room) = room {
            let last = self.page_count(&room) - 1;
            if self.pages.page > last {
                self.go_to(last, None, &room, Instant::now());
            }
        }
    }

    pub fn settle(&mut self) {
        self.glides.fill(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> Room {
        Room { icon: RectF::new(30.0, 170.0, 58.0, 58.0), area: RectF::new(12.0, 40.0, 408.0, 800.0), cell: (94.0, 110.0) }
    }

    #[test]
    fn the_grid_grows_as_in_android() {
        let g = |n| grid(n, (4, 4));
        assert_eq!([g(1), g(2), g(3), g(4), g(5), g(7), g(9), g(10), g(13), g(16)], [(1, 1), (2, 1), (2, 2), (2, 2), (3, 2), (3, 3), (3, 3), (4, 3), (4, 4), (4, 4)]);
        assert_eq!(grid(5, (3, 1)), (3, 1));
    }

    #[test]
    fn it_opens_over_its_icon_and_stays_on_the_screen() {
        let r = room();
        let p = r.panel(4);
        assert_eq!(p.x, r.area.x, "at the edge");
        assert!(p.y > r.area.y && p.contains(r.icon.center().0, r.icon.center().1));
        assert_eq!([r.pages(1), r.pages(16), r.pages(17), r.pages(40)], [1, 1, 2, 3]);
        assert!(r.cell_of(15, 40).bottom() <= r.panel(40).bottom() - FOOTER + 0.5);
        assert_eq!((r.panel(16), r.cell_of(16, 40)), (r.panel(40), r.cell_of(0, 40)), "a new page is as the first");
        // Closed it is the icon itself.
        let f = OpenFolder::new(PathBuf::new(), String::new(), Vec::new(), Instant::now());
        assert_eq!(f.shape(&r, f.since).0, r.icon);
    }
}
