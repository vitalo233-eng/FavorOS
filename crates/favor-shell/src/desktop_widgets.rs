//! Widgets on the home screen under a finger: the list they are taken from, carrying one, the
//! frame that changes its size.
//!
//! Ported from Launcher3 of Android 17 (`AppWidgetResizeFrameCompose`, `ResizeFrame`,
//! `ResizeManager`, `LauncherAppWidgetProviderInfo.initSpans`, the widget picker), Copyright The
//! Android Open Source Project, Apache License 2.0.

use slint::Model;

use super::*;
use crate::tray::Player;
use crate::ui::{DeskWidgets, DesktopWidget, WidgetCard, WidgetLine};

/// So much of a cell further, and the widget has the next size.
const RESIZE_THRESHOLD: f32 = 0.66;
/// Half of `TouchTargetSize`: so near to an edge a finger takes it.
const REACH: f32 = 24.0;
/// The press after the finger rested comes from the same place.
const SAME_PLACE: f32 = 14.0;
/// `DRAG_VIEW_DROP_DURATION`
const RETURNS: Duration = Duration::from_millis(285);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Digital,
    Analog,
    Calendar,
    Music,
    Batteries,
    Notes,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Digital, Kind::Analog, Kind::Calendar, Kind::Music, Kind::Batteries, Kind::Notes];

    fn as_str(self) -> &'static str {
        match self {
            Kind::Digital => "digital-clock",
            Kind::Analog => "analog-clock",
            Kind::Calendar => "calendar",
            Kind::Music => "music",
            Kind::Batteries => "batteries",
            Kind::Notes => "notes",
        }
    }

    /// The first size and the least one in dp (`minWidth`, `minResizeWidth` of the providers in
    /// DeskClock, Calendar and Music).
    fn sizes(self) -> ((f32, f32), (f32, f32)) {
        match self {
            Kind::Digital => ((206.0, 129.0), (136.0, 55.0)),
            Kind::Analog => ((110.0, 110.0), (55.0, 59.0)),
            Kind::Calendar => ((110.0, 180.0), (110.0, 110.0)),
            Kind::Music => ((250.0, 40.0), (180.0, 40.0)),
            Kind::Batteries | Kind::Notes => ((180.0, 150.0), (110.0, 110.0)),
        }
    }

    /// Its words come from `favor-widgets --say`.
    fn is_told(self) -> bool {
        matches!(self, Kind::Calendar | Kind::Batteries | Kind::Notes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Widget {
    pub kind: Kind,
    pub block: Block,
}

impl Widget {
    pub(super) fn to_line(self) -> String {
        let b = self.block;
        format!("{} {} {} {} {}", self.kind.as_str(), b.cell.col, b.cell.row, b.cols, b.rows)
    }

    pub(super) fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        let kind = parts.next()?;
        let kind = Kind::ALL.into_iter().find(|k| k.as_str() == kind)?;
        let mut n = || parts.next()?.parse::<u32>().ok().filter(|n| *n < SCREEN_COL_STRIDE);
        let (col, row, cols, rows) = (n()?, n()?, n()?, n()?);
        let sane = (1..PAGE_COLS).contains(&cols) && (1..PAGE_COLS).contains(&rows);
        sane.then_some(Self { kind, block: Block { cell: GridCell { col, row }, cols, rows } })
    }
}

/// The widget under the finger.
#[derive(Debug, Clone)]
pub(super) struct Carried {
    widget: Widget,
    /// Its place among the saved ones; none when it comes from the list.
    index: Option<usize>,
    origin: (f32, f32),
    pub(super) start: (f32, f32),
    pub(super) d: (f32, f32),
}

/// The edges a finger holds: -1 left or top, 1 right or bottom.
#[derive(Debug, Clone)]
pub(super) struct Resize {
    index: usize,
    edges: (i32, i32),
    start: (f32, f32),
    d: (f32, f32),
    rect: RectF,
    /// How many cells it went already.
    steps: (i32, i32),
    /// How everything lay: the icons come back when it gets smaller again.
    before: SavedLayout,
    moved: bool,
}

#[derive(Debug, Clone)]
pub(super) enum Drag {
    Pending { index: usize, x: f32, y: f32 },
    Card { kind: Kind, x: f32, y: f32 },
    Add(Kind),
    Carry(Carried),
    Resize(Resize),
}

pub(super) struct Widgets {
    /// The one with the frame, and the edge whose buttons are shown.
    frame: Option<usize>,
    buttons: Option<(i32, i32)>,
    /// Where the finger rested on a widget or on a card of the list.
    held: Option<(f32, f32)>,
    glide: Option<(usize, Glide)>,
    removed: Option<Widget>,
    /// The list, and the card with the button.
    picker: Option<Option<Kind>>,
    model: Rc<VecModel<DesktopWidget>>,
    player: Option<Player>,
    news_tx: Sender<String>,
    news_rx: Receiver<String>,
    asked: bool,
}

impl Default for Widgets {
    fn default() -> Self {
        let (news_tx, news_rx) = mpsc::channel();
        Self {
            frame: None,
            buttons: None,
            held: None,
            glide: None,
            removed: None,
            picker: None,
            model: Rc::default(),
            player: None,
            news_tx,
            news_rx,
            asked: false,
        }
    }
}

/// `getSpanIncrement`
fn steps(part: f32) -> i32 {
    if part.abs() > RESIZE_THRESHOLD { part.round() as i32 } else { 0 }
}

/// Moves one end of `from..from + len` by `by`, within `least` and `end`. Returns the way it went.
fn stretch(from: i32, len: i32, edge: i32, by: i32, least: i32, end: i32) -> (i32, i32, i32) {
    match edge {
        -1 => {
            let to = (from + by).max(0).min(from + len - least);
            if to > from && len <= least { (from, len, 0) } else { (to, from + len - to, to - from) }
        }
        1 => {
            let to = (len + by).min(end - from).max(least.min(len));
            (from, to, to - len)
        }
        _ => (from, len, 0),
    }
}

/// Where the icons under `block` go: each to the nearest free place of the page. `None`: no room.
fn displace(b: &GridBounds, places: &HashMap<usize, GridCell>, block: Block) -> Option<HashMap<usize, GridCell>> {
    let mut under: Vec<(usize, GridCell)> = places.iter().filter(|(_, c)| block.contains(**c)).map(|(i, c)| (*i, *c)).collect();
    under.sort_by_key(|(_, c)| (c.row, c.col));
    let mut taken: HashSet<GridCell> = places.values().copied().chain(block.cells()).collect();
    let page = block.cell.col / PAGE_COLS;
    let mut out = HashMap::new();
    for (i, cell) in under {
        let r = b.cell_rect(cell);
        let to = b.nearest_free_cell(r.x, r.y, &taken).filter(|c| b.paged.is_none() || c.col / PAGE_COLS == page)?;
        taken.insert(to);
        out.insert(i, to);
    }
    Some(out)
}

impl GridBounds {
    fn fits(&self, b: Block) -> bool {
        b.cells().all(|c| self.is_valid_cell(c))
    }

    /// Columns and rows of the page.
    fn page_size(&self, page: u32) -> (u32, u32) {
        let area = self.area_of(GridCell { col: page * PAGE_COLS, row: 0 }).map_or(self.area, |(a, _)| a);
        (self.cols_in(area), self.rows_in(area))
    }

    /// The free place for so many cells nearest to `(x, y)`; icons are not in its way.
    fn nearest_block(&self, page: u32, (cols, rows): (u32, u32), (x, y): (f32, f32)) -> Option<Block> {
        let (w, h) = self.page_size(page);
        let mut best: Option<(Block, f32)> = None;
        for row in 0..(h + 1).saturating_sub(rows) {
            for col in 0..(w + 1).saturating_sub(cols) {
                let b = Block { cell: GridCell { col: page * PAGE_COLS + col, row }, cols, rows };
                let r = self.block_rect(b);
                let far = (r.x - x).hypot(r.y - y);
                if best.is_none_or(|(_, f)| far < f) && self.fits(b) {
                    best = Some((b, far));
                }
            }
        }
        best.map(|(b, _)| b)
    }

    /// How many places of the page are under widgets.
    pub(super) fn covered(&self, page: u32) -> u32 {
        self.blocks.iter().flatten().filter(|b| b.cell.col / PAGE_COLS == page).map(|b| b.cols * b.rows).sum()
    }
}

impl DesktopLayer {
    fn has_widgets(&self) -> bool {
        self.touch && self.home
    }

    pub(super) fn carried_widget(&self) -> Option<&Carried> {
        match &self.drag {
            DragState::Widget(Drag::Carry(c)) => Some(c),
            _ => None,
        }
    }

    pub fn widgets(&self) -> &[Widget] {
        &self.saved_layout.widgets
    }

    /// Gives every widget its place. On a turned screen that may be another one, which is not kept.
    pub(super) fn seat_widgets(&self, b: &mut GridBounds) {
        if !self.has_widgets() {
            return;
        }
        let carried = self.carried_widget().and_then(|c| c.index);
        let all = || self.saved_layout.widgets.iter().enumerate().take(MAX_WIDGETS).filter(|(i, _)| Some(*i) != carried);
        for (i, w) in all() {
            if b.fits(w.block) {
                b.blocks[i] = Some(w.block);
            }
        }
        for (i, w) in all() {
            if b.blocks[i].is_some() {
                continue;
            }
            let pages = b.paged.map_or(1, |p| p.count);
            let page = (w.block.cell.col / PAGE_COLS).min(pages - 1);
            let at = b.cell_rect(GridCell { col: page * PAGE_COLS + w.block.cell.col % PAGE_COLS, row: w.block.cell.row });
            let seat = std::iter::once(page).chain((0..pages).filter(|p| *p != page)).find_map(|p| {
                let (cols, rows) = b.page_size(p);
                b.nearest_block(p, (w.block.cols.min(cols), w.block.rows.min(rows)), (at.x, at.y))
            });
            b.blocks[i] = seat;
        }
    }

    /// The pages with widgets that stay where they are.
    pub(super) fn widget_pages(&self) -> impl Iterator<Item = u32> + '_ {
        let carried = self.carried_widget().and_then(|c| c.index);
        let shown = self.has_widgets();
        self.saved_layout.widgets.iter().enumerate().filter(move |(i, _)| shown && Some(*i) != carried).map(|(_, w)| w.block.cell.col / PAGE_COLS)
    }

    fn spans(&self, b: &GridBounds, page: u32, (w, h): (f32, f32)) -> (u32, u32) {
        let (cols, rows) = b.page_size(page);
        let k = self.sizes.0;
        let n = |v: f32, cell: f32, gap: f32| ((v * k + gap) / (cell + gap)).ceil().max(1.0) as u32;
        (n(w, b.cell_w, b.gap_x).min(cols), n(h, b.cell_h, b.gap_y).min(rows))
    }

    fn widget_rect(&self, i: usize, b: &GridBounds, now: Instant) -> Option<RectF> {
        if let Some(c) = self.carried_widget().filter(|c| c.index == Some(i)) {
            return Some(self.carried_rect(c, b));
        }
        let r = b.block_rect((*b.blocks.get(i)?)?);
        let glide = self.widgets.glide.as_ref().filter(|(g, _)| *g == i);
        let (x, y) = glide.map_or((r.x, r.y), |(_, g)| g.at((r.x, r.y), now));
        Some(RectF { x, y, ..r })
    }

    /// It stays under the finger when the page moves.
    fn carried_rect(&self, c: &Carried, b: &GridBounds) -> RectF {
        let r = b.block_rect(Block { cell: GridCell { col: 0, row: 0 }, ..c.widget.block });
        RectF { x: c.origin.0 + c.d.0 - self.pages.x(), y: c.origin.1 + c.d.1, ..r }
    }

    /// Where widget `i` is.
    pub fn widget_place(&self, i: usize) -> Option<RectF> {
        self.widget_rect(i, &self.grid_bounds(), Instant::now())
    }

    fn widget_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.has_widgets() || !self.component.get_show_icons() {
            return None;
        }
        let b = self.grid_bounds();
        b.blocks.iter().position(|w| w.is_some_and(|w| b.is_seen(w.cell) && b.block_rect(w).contains(x, y)))
    }

    // ---------- What is seen ----------

    pub(super) fn push_widgets(&self, b: &GridBounds, now: Instant) {
        let mut rows = Vec::new();
        let mut above = None;
        let row = |kind: Kind, r: RectF, carried| DesktopWidget { kind: kind as i32, x: r.x, y: r.y, w: r.w, h: r.h, carried };
        if self.has_widgets() {
            let carried = self.carried_widget();
            for (i, w) in self.saved_layout.widgets.iter().enumerate() {
                let Some(r) = self.widget_rect(i, b, now) else { continue };
                let up = carried.is_some_and(|c| c.index == Some(i));
                let flies = self.widgets.glide.as_ref().is_some_and(|(g, _)| *g == i);
                if up || flies { above = Some(row(w.kind, r, up)) } else { rows.push(row(w.kind, r, false)) }
            }
            if let Some(c) = carried.filter(|c| c.index.is_none()) {
                above = Some(row(c.widget.kind, self.carried_rect(c, b), true));
            }
        }
        rows.extend(above);
        let model = &self.widgets.model;
        if model.row_count() != rows.len() {
            model.set_vec(rows);
            self.component.set_widgets(ModelRc::from(model.clone()));
        } else {
            for (i, r) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&r) {
                    model.set_row_data(i, r);
                }
            }
        }
        self.show_frame(b);
    }

    fn frame_rect(&self, b: &GridBounds) -> Option<RectF> {
        let i = self.widgets.frame?;
        let DragState::Widget(Drag::Resize(z)) = &self.drag else { return self.widget_rect(i, b, Instant::now()) };
        let r = z.rect;
        // It cannot be pulled together altogether.
        let (dx, dy) = (z.d.0, z.d.1);
        let (mut x, mut y, mut right, mut bottom) = (r.x, r.y, r.right(), r.bottom());
        match z.edges.0 {
            -1 => x = (x + dx).min(right - 2.0 * REACH),
            1 => right = (right + dx).max(x + 2.0 * REACH),
            _ => {}
        }
        match z.edges.1 {
            -1 => y = (y + dy).min(bottom - 2.0 * REACH),
            1 => bottom = (bottom + dy).max(y + 2.0 * REACH),
            _ => {}
        }
        Some(RectF::new(x, y, right - x, bottom - y))
    }

    fn show_frame(&self, b: &GridBounds) {
        let c = &self.component;
        let rect = self.frame_rect(b).filter(|_| self.carried_widget().is_none());
        c.set_wframe_shown(rect.is_some());
        let Some(r) = rect else { return };
        c.set_wframe_x(r.x);
        c.set_wframe_y(r.y);
        c.set_wframe_w(r.w);
        c.set_wframe_h(r.h);
        let held = match &self.drag {
            DragState::Widget(Drag::Resize(z)) if z.moved => z.edges,
            _ => (0, 0),
        };
        c.set_wframe_held_x(held.0);
        c.set_wframe_held_y(held.1);
        let e = self.widgets.buttons.unwrap_or_default();
        c.set_wframe_button_x(e.0);
        c.set_wframe_button_y(e.1);
        if e != (0, 0) {
            c.set_wframe_grows(self.one_step(e, true).is_some());
            c.set_wframe_shrinks(self.one_step(e, false).is_some());
        }
    }

    /// The time on the clocks; every minute.
    pub(super) fn widgets_clock(&mut self, settings: &Settings) -> bool {
        let t = clock::now(&settings.locale.timezone);
        let (day, month) = (clock::long_date(&t, &settings.locale.language), clock::short_date(&t, &settings.locale.language));
        let g = self.component.global::<DeskWidgets>();
        let text = clock::time_text(&t, settings.panel.clock_24h, false);
        let news = g.get_time().as_str() != text || g.get_day().as_str() != day;
        if news {
            g.set_time(text.into());
            g.set_day(day.into());
            g.set_date(month.into());
            let minute = t.minute as f32 / 60.0;
            g.set_minute_hand(minute);
            g.set_hour_hand(((t.hour % 12) as f32 + minute) / 12.0);
            self.ask_news();
        }
        news && !self.saved_layout.widgets.is_empty()
    }

    pub fn set_player(&mut self, player: Option<&Player>) {
        let g = self.component.global::<DeskWidgets>();
        g.set_song_there(player.is_some());
        if let Some(p) = player {
            g.set_song(p.title.as_str().into());
            g.set_artist(p.artist.as_str().into());
            g.set_playing(p.playing);
            g.set_can_next(p.can_next);
            g.set_can_previous(p.can_previous);
            g.set_cover(if p.cover.size().width > 0 { p.cover.clone() } else { p.art.clone() });
        }
        self.widgets.player = player.cloned();
        self.adapter.request_redraw_now();
    }

    /// Asks for events, batteries and notes when a widget shows them. Only in the running desktop.
    fn ask_news(&mut self) {
        let told = self.saved_layout.widgets.iter().any(|w| w.kind.is_told());
        let runs = self.wakeup.lock().is_ok_and(|w| w.is_some());
        if self.widgets.asked || !runs || !self.has_widgets() || !(told || self.widgets.picker.is_some()) {
            return;
        }
        let (tx, wakeup) = (self.widgets.news_tx.clone(), self.wakeup.clone());
        let asks = std::thread::Builder::new().name("widget-news".into()).spawn(move || {
            let out = favor_fileops::apps::user_command(&["favor-widgets", "--say"]).stdin(std::process::Stdio::null()).output();
            let text = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
            let _ = tx.send(text.unwrap_or_default());
            trigger_wakeup(&wakeup);
        });
        self.widgets.asked = asks.is_ok();
    }

    pub(super) fn poll_news(&mut self) -> bool {
        let mut came = false;
        while let Ok(text) = self.widgets.news_rx.try_recv() {
            self.widgets.asked = false;
            if !text.is_empty() {
                self.set_news(&text);
                came = true;
            }
        }
        came
    }

    /// What `favor-widgets --say` said: a line for each card, its rows after it.
    pub fn set_news(&mut self, text: &str) {
        let g = self.component.global::<DeskWidgets>();
        let mut cards: HashMap<&str, (&str, Vec<WidgetLine>)> = HashMap::new();
        let mut card = "";
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f[..] {
                ["card", kind, empty] => {
                    card = kind;
                    cards.insert(kind, (empty, Vec::new()));
                }
                ["row", title, detail, value, percent] => {
                    if let Some((_, rows)) = cards.get_mut(card) {
                        rows.push(WidgetLine { title: title.into(), detail: detail.into(), value: value.into(), percent: percent.parse().unwrap_or(-1) });
                    }
                }
                _ => {}
            }
        }
        for (kind, (empty, rows)) in cards {
            let rows = ModelRc::new(VecModel::from(rows));
            match kind {
                "agenda" => {
                    g.set_events(rows);
                    g.set_events_empty(empty.into());
                }
                "batteries" => {
                    g.set_batteries(rows);
                    g.set_batteries_empty(empty.into());
                }
                "notes" => {
                    g.set_notes(rows);
                    g.set_notes_empty(empty.into());
                }
                _ => {}
            }
        }
        self.adapter.request_redraw_now();
    }

    // ---------- The list ----------

    pub fn is_picker_open(&self) -> bool {
        self.widgets.picker.is_some()
    }

    pub fn open_picker(&mut self) {
        if !self.has_widgets() {
            return;
        }
        self.close_folder();
        self.widgets.frame = None;
        self.widgets.picker = Some(None);
        self.ask_news();
        self.show_picker();
        self.push_items_to_slint();
    }

    pub fn close_picker(&mut self) {
        if self.widgets.picker.take().is_some() {
            self.component.set_picker_shown(false);
            self.adapter.request_redraw_now();
        }
    }

    /// Something lies over the desktop that Back closes.
    pub fn has_open(&self) -> bool {
        self.is_folder_open() || self.is_picker_open() || self.widgets.frame.is_some()
    }

    pub fn close_open(&mut self) {
        if self.is_folder_open() {
            self.close_folder();
        }
        self.close_picker();
        if self.widgets.frame.take().is_some() {
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
        }
    }

    /// The panel and its cards.
    fn picker_rects(&self) -> (RectF, Vec<(Kind, RectF)>) {
        const PAD: f32 = 16.0;
        const GAP: f32 = 12.0;
        let k = self.sizes.0;
        let head = 98.0 * k;
        let main = self.main_screen();
        let top = main.y + self.top_inset + 8.0;
        let room = (main.bottom() - self.dock_insets.0 - 8.0 - top).max(160.0);
        let w = (main.w - self.dock_insets.1 - self.dock_insets.2 - 16.0).min(900.0 * k);
        let n = Kind::ALL.len();
        let size = |cols: usize| {
            let rows = n.div_ceil(cols) as f32;
            ((w - 2.0 * PAD - GAP * (cols as f32 - 1.0)) / cols as f32, (room - head - PAD - GAP * (rows - 1.0)) / rows)
        };
        // As few columns as leave the cards tall enough.
        let cols = [2, 3, 6].into_iter().find(|c| size(*c).1 >= 170.0 * k).unwrap_or(6);
        let (cw, ch) = size(cols);
        let ch = ch.min(260.0 * k);
        let rows = n.div_ceil(cols) as f32;
        let h = head + rows * ch + (rows - 1.0) * GAP + PAD;
        let panel = RectF::new(main.x + self.dock_insets.1 + (main.w - self.dock_insets.1 - self.dock_insets.2 - w) / 2.0, top + room - h, w, h);
        let cards = Kind::ALL.into_iter().enumerate().map(|(i, kind)| {
            let (c, r) = ((i % cols) as f32, (i / cols) as f32);
            (kind, RectF::new(panel.x + PAD + c * (cw + GAP), panel.y + head + r * (ch + GAP), cw, ch))
        });
        (panel, cards.collect())
    }

    /// The words under the picture of a card, where the button comes.
    fn card_words(&self, r: RectF) -> RectF {
        let h = 52.0 * self.sizes.0;
        RectF { y: r.bottom() - h, h, ..r }
    }

    /// Where the card of `kind` and its button are.
    pub fn picker_card(&self, kind: Kind) -> Option<(RectF, RectF)> {
        self.is_picker_open().then(|| self.picker_rects().1)?.into_iter().find(|(k, _)| *k == kind).map(|(_, r)| (r, self.card_words(r)))
    }

    fn show_picker(&self) {
        let Some(chosen) = self.widgets.picker else { return };
        let (panel, cards) = self.picker_rects();
        let b = self.grid_bounds();
        let c = &self.component;
        c.set_picker_x(panel.x);
        c.set_picker_y(panel.y);
        c.set_picker_w(panel.w);
        c.set_picker_h(panel.h);
        let cards = cards.into_iter().map(|(kind, r)| {
            let (cols, rows) = self.spans(&b, self.pages.page, kind.sizes().0);
            let size = b.block_rect(Block { cell: GridCell { col: 0, row: 0 }, cols, rows });
            WidgetCard {
                kind: kind as i32,
                x: r.x - panel.x,
                y: r.y - panel.y,
                w: r.w,
                h: r.h,
                words: self.card_words(r).h,
                size: format!("{cols} × {rows}").into(),
                shape: size.w / size.h,
                chosen: chosen == Some(kind),
            }
        });
        c.set_picker_cards(ModelRc::new(VecModel::from(cards.collect::<Vec<_>>())));
        c.set_picker_shown(true);
        self.adapter.request_redraw_now();
    }

    fn picker_button(&mut self, pressed: bool, left: bool, x: f32, y: f32) {
        let (panel, cards) = self.picker_rects();
        let card = cards.into_iter().find(|(_, r)| r.contains(x, y));
        match (pressed, left) {
            // The finger rests on a card: it takes the widget along when it moves on.
            (true, false) => self.widgets.held = card.map(|_| (x, y)),
            (true, true) if !panel.contains(x, y) => self.close_picker(),
            (true, true) => {
                let chosen = self.widgets.picker.flatten();
                if let Some((kind, r)) = card {
                    let adds = chosen == Some(kind) && self.card_words(r).contains(x, y);
                    self.drag = DragState::Widget(if adds { Drag::Add(kind) } else { Drag::Card { kind, x, y } });
                }
            }
            (false, true) => match std::mem::replace(&mut self.drag, DragState::None) {
                DragState::Widget(Drag::Add(kind)) => self.add_widget(kind),
                DragState::Widget(Drag::Card { kind, .. }) => {
                    self.widgets.picker = Some((self.widgets.picker.flatten() != Some(kind)).then_some(kind));
                    self.show_picker();
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// The button of the list: the first free place from the shown page on, else a new page.
    pub fn add_widget(&mut self, kind: Kind) {
        self.close_picker();
        if self.saved_layout.widgets.len() >= MAX_WIDGETS {
            return;
        }
        let mut b = self.grid_bounds();
        let taken: HashSet<GridCell> = self.placed.iter().map(|p| p.cell).collect();
        if let Some(p) = b.paged.as_mut() {
            p.count = (p.count + 1).min(MOST_PAGES);
        }
        let pages = b.paged.map_or(1, |p| p.count);
        let found = (self.pages.page..pages).chain(0..self.pages.page).find_map(|page| {
            let (cols, rows) = self.spans(&b, page, kind.sizes().0);
            let (w, h) = b.page_size(page);
            let free = |cell: GridCell| b.is_valid_cell(cell) && !taken.contains(&cell);
            (0..(h + 1).saturating_sub(rows))
                .flat_map(|row| (0..(w + 1).saturating_sub(cols)).map(move |col| GridCell { col: page * PAGE_COLS + col, row }))
                .map(|cell| Block { cell, cols, rows })
                .find(|b| b.cells().all(free))
        });
        let Some(block) = found else { return };
        self.saved_layout.widgets.push(Widget { kind, block });
        self.widgets_changed();
        self.widgets.frame = Some(self.saved_layout.widgets.len() - 1);
        let page = block.cell.col / PAGE_COLS;
        if self.is_paged() && page != self.pages.page {
            self.go_to_page(page, Duration::from_millis(750));
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn widgets_changed(&mut self) {
        let _ = self.saved_layout.save(&self.desktop_path);
        self.recompute_layout();
        self.ask_news();
    }

    // ---------- The finger ----------

    /// The finger holds something here: what it does is no turning of the page.
    pub fn holds_finger(&self) -> bool {
        matches!(self.drag, DragState::Widget(Drag::Resize(_)))
    }

    /// It went away without letting go here.
    pub(super) fn widget_left(&mut self) {
        self.widgets.held = None;
        if matches!(self.drag, DragState::Widget(Drag::Pending { .. } | Drag::Card { .. } | Drag::Add(_))) {
            self.drag = DragState::None;
        }
    }

    fn is_held(&self, x: f32, y: f32) -> bool {
        self.widgets.held.is_some_and(|(hx, hy)| (x - hx).hypot(y - hy) <= SAME_PLACE)
    }

    /// Returns true when the motion is dealt with.
    pub(super) fn widget_motion(&mut self, x: f32, y: f32) -> bool {
        let far = |sx: f32, sy: f32| (x - sx).hypot(y - sy) >= DRAG_THRESHOLD_PX;
        let DragState::Widget(drag) = &mut self.drag else { return self.is_picker_open() };
        match drag {
            Drag::Pending { index, x: sx, y: sy } if far(*sx, *sy) => {
                let (index, start) = (*index, (*sx, *sy));
                let (Some(r), Some(w)) = (self.widget_place(index), self.saved_layout.widgets.get(index).copied()) else {
                    self.drag = DragState::None;
                    return true;
                };
                self.take_widget(Carried { widget: w, index: Some(index), origin: (r.x, r.y), start, d: (0.0, 0.0) });
                self.carry_widget(x, y);
            }
            Drag::Card { kind, x: sx, y: sy } if far(*sx, *sy) => {
                let (kind, start) = (*kind, (*sx, *sy));
                if !self.is_held(start.0, start.1) || self.saved_layout.widgets.len() >= MAX_WIDGETS {
                    self.drag = DragState::None;
                    return true;
                }
                let b = self.grid_bounds();
                let (cols, rows) = self.spans(&b, self.pages.page, kind.sizes().0);
                let block = Block { cell: GridCell { col: 0, row: 0 }, cols, rows };
                let r = b.block_rect(block);
                self.close_picker();
                let origin = (start.0 - r.w / 2.0, start.1 - r.h / 2.0);
                self.take_widget(Carried { widget: Widget { kind, block }, index: None, origin, start, d: (0.0, 0.0) });
                self.carry_widget(x, y);
            }
            Drag::Carry(_) => self.carry_widget(x, y),
            Drag::Resize(z) => {
                z.d = (x - z.start.0, y - z.start.1);
                z.moved |= z.d.0.hypot(z.d.1) >= DRAG_THRESHOLD_PX;
                if z.moved {
                    self.widgets.buttons = None;
                    self.resize_goes_on();
                }
                self.push_items_to_slint();
                self.adapter.request_redraw_now();
            }
            _ => {}
        }
        true
    }

    fn take_widget(&mut self, c: Carried) {
        self.widgets.frame = None;
        self.widgets.held = None;
        self.widgets.glide = None;
        self.glides.clear();
        self.carry.span = (c.widget.block.cols, c.widget.block.rows);
        self.drag = DragState::Widget(Drag::Carry(c));
        self.show_pages();
        self.show_targets();
    }

    fn carry_widget(&mut self, x: f32, y: f32) {
        let taken = self.over_targets(x, y);
        let to = self.under(x, y);
        if let DragState::Widget(Drag::Carry(c)) = &mut self.drag {
            c.d = (to.0 - c.start.0, to.1 - c.start.1);
        }
        if !taken {
            self.widget_over(Instant::now());
            self.carried_at_side(x);
        }
        self.tick_shrink(Instant::now());
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    /// The place it would get now, and where the icons there go.
    fn widget_target(&self, b: &GridBounds, places: &HashMap<usize, GridCell>) -> Option<(Block, Option<HashMap<usize, GridCell>>)> {
        let c = self.carried_widget()?;
        let at = (c.origin.0 + c.d.0, c.origin.1 + c.d.1);
        let size = (c.widget.block.cols, c.widget.block.rows);
        let block = b.nearest_block(self.pages.page, size, at)?;
        Some((block, displace(b, places, block)))
    }

    fn widget_over(&mut self, now: Instant) {
        let (b, places) = (self.grid_bounds(), self.places_beside(&[]));
        let Some((block, room)) = self.widget_target(&b, &places) else {
            self.others_move(now, |s| s.carry.end(now));
            return;
        };
        let taken = room.as_ref().is_none_or(|r| !r.is_empty());
        let mut other = false;
        self.others_move(now, |s| other = s.carry.over(Some(block.cell), taken, now));
        if !other {
            return;
        }
        if !taken {
            self.frame_over(block.cell, now);
        } else if let Some(room) = room {
            self.carry.hint(&b, &places, &room);
        }
    }

    /// It has been over icons for long enough: they go.
    pub(super) fn widget_makes_room(&mut self, now: Instant) {
        let (b, places) = (self.grid_bounds(), self.places_beside(&[]));
        let Some((block, room)) = self.widget_target(&b, &places) else { return };
        let made = room.is_some();
        self.others_move(now, |s| {
            if let Some(room) = &room {
                s.carry.hint(&b, &places, room);
            }
            s.carry.make(room, now);
        });
        if made {
            self.frame_over(block.cell, now);
        }
    }

    fn put_widget(&mut self, c: Carried, place: Option<DropPlace>) {
        let now = Instant::now();
        if place.is_some() {
            self.drag = DragState::None;
            self.show_targets();
            if let Some(i) = c.index.filter(|i| *i < self.saved_layout.widgets.len()) {
                self.widgets.removed = Some(self.saved_layout.widgets.remove(i));
                self.widgets_changed();
                self.show_snack();
            }
            self.carry_ends();
            self.push_items_to_slint();
            return;
        }
        let (b, places) = (self.grid_bounds(), self.places_beside(&[]));
        let target = self.widget_target(&b, &places).and_then(|(block, room)| Some((block, room?)));
        let from = self.carried_rect(&c, &b);
        self.drag = DragState::None;
        self.show_targets();
        let mut index = c.index;
        self.others_move(now, |s| {
            if let Some((block, room)) = target {
                s.give_places(room);
                let w = Widget { block, ..c.widget };
                match index {
                    Some(i) => s.saved_layout.widgets[i] = w,
                    None => {
                        s.saved_layout.widgets.push(w);
                        index = Some(s.saved_layout.widgets.len() - 1);
                    }
                }
                let _ = s.saved_layout.save(&s.desktop_path);
            }
            s.carry.end(now);
            s.pages.held_at(0, now);
            s.recompute_layout();
        });
        if let Some(i) = index {
            if self.animations_enabled {
                let glide = Glide { from: (from.x, from.y), since: now, takes: RETURNS, drop: true };
                self.widgets.glide = Some((i, glide));
            }
            // As `Workspace.onDrop`: what was put down can be made larger at once.
            self.widgets.frame = Some(i);
            self.widgets.buttons = None;
        }
        self.ask_news();
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }

    fn give_places(&mut self, room: HashMap<usize, GridCell>) {
        for (i, cell) in room {
            if let Some(e) = self.entries.get(i) {
                self.saved_layout.positions.insert(e.name.clone(), cell);
            }
        }
    }

    pub(super) fn tick_widgets(&mut self, now: Instant) -> bool {
        let Some((_, g)) = &self.widgets.glide else { return false };
        if g.is_over(now) {
            self.widgets.glide = None;
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
        self.widgets.glide.is_some()
    }

    pub(super) fn widgets_turn(&mut self, by: f32) {
        if let Some((_, g)) = self.widgets.glide.as_mut() {
            g.from.0 -= by;
        }
    }

    /// Undo of the word that it was removed. False: it was something else.
    pub(super) fn widget_comes_back(&mut self) -> bool {
        let Some(w) = self.widgets.removed.take() else { return false };
        self.saved_layout.widgets.push(w);
        self.widgets_changed();
        true
    }

    pub(super) fn forget_removed_widget(&mut self) {
        self.widgets.removed = None;
    }

    /// Returns true when the button is dealt with.
    pub(super) fn widget_button(&mut self, pressed: bool, left: bool, right: bool) -> bool {
        let (x, y) = self.last_pointer;
        if !self.has_widgets() || !(left || right) {
            return false;
        }
        if self.is_picker_open() {
            self.picker_button(pressed, left, x, y);
            return true;
        }
        if !pressed {
            let DragState::Widget(drag) = &self.drag else { return false };
            let drag = drag.clone();
            let place = self.over_target.take();
            self.component.set_target_at(0);
            match drag {
                Drag::Carry(c) => self.put_widget(c, place),
                Drag::Resize(z) => self.resize_ends(z),
                Drag::Pending { index, .. } => {
                    self.drag = DragState::None;
                    self.tap_widget(index, x, y);
                }
                _ => self.drag = DragState::None,
            }
            return true;
        }
        if right {
            let Some(i) = self.widget_at(x, y) else {
                self.widgets.held = None;
                if self.widgets.frame.take().is_some() {
                    self.push_items_to_slint();
                }
                return false;
            };
            self.drag = DragState::None;
            self.widgets.frame = Some(i);
            self.widgets.buttons = None;
            self.widgets.held = Some((x, y));
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
            return true;
        }
        if self.snack_pressed(x, y) {
            return true;
        }
        if self.widgets.frame.is_some() && !self.is_held(x, y) && self.press_frame(x, y) {
            return true;
        }
        let at = self.widget_at(x, y);
        if self.widgets.frame.take().is_some() {
            self.widgets.buttons = None;
            self.push_items_to_slint();
            self.adapter.request_redraw_now();
        }
        if let Some(index) = at {
            self.selected.clear();
            self.drag = DragState::Widget(Drag::Pending { index, x, y });
            self.push_items_to_slint();
        }
        at.is_some()
    }

    fn tap_widget(&mut self, i: usize, x: f32, y: f32) {
        let (Some(w), Some(r)) = (self.saved_layout.widgets.get(i).copied(), self.widget_place(i)) else { return };
        let run = |program: &str, args: &[&str]| DesktopAction::LaunchCommand { program: program.into(), args: args.iter().map(|a| a.to_string()).collect() };
        let action = match w.kind {
            Kind::Digital | Kind::Analog | Kind::Calendar => run("favor-calendar", &[]),
            Kind::Notes => run("favor-notes", &[]),
            Kind::Batteries => run("favor-settings", &["--page", "power"]),
            Kind::Music => {
                let Some(p) = self.widgets.player.as_ref() else { return };
                let command = match song_button(r, x, y) {
                    Some(0) if p.can_previous => "previous",
                    Some(1) => "toggle",
                    Some(2) if p.can_next => "next",
                    Some(_) => return,
                    None => "raise",
                };
                DesktopAction::Player { name: p.name.clone(), command: command.into() }
            }
        };
        self.actions.borrow_mut().push(action);
    }

    // ---------- The size ----------

    /// A press on the frame: its buttons or an edge. False: beside it.
    fn press_frame(&mut self, x: f32, y: f32) -> bool {
        let b = self.grid_bounds();
        let (Some(index), Some(r)) = (self.widgets.frame, self.frame_rect(&b)) else { return false };
        if let Some(edge) = self.widgets.buttons {
            let (cx, cy) = edge_middle(r, edge);
            // Along the side the edge goes to: the further one makes it larger.
            let (along, across, out) = if edge.0 != 0 { (x - cx, y - cy, edge.0) } else { (y - cy, x - cx, edge.1) };
            if along.abs() <= 2.0 * REACH && across.abs() <= REACH {
                if let Some((block, _)) = self.one_step(edge, along * out as f32 > 0.0) {
                    let before = self.saved_layout.clone();
                    self.size_becomes(index, block, &before);
                    let _ = self.saved_layout.save(&self.desktop_path);
                }
                self.push_items_to_slint();
                self.adapter.request_redraw_now();
                return true;
            }
        }
        let near = |at: f32, low: f32, high: f32| {
            let (l, h) = ((at - low).abs(), (at - high).abs());
            if l.min(h) > REACH { 0 } else if l < h { -1 } else { 1 }
        };
        let all = RectF::new(r.x - REACH, r.y - REACH, r.w + 2.0 * REACH, r.h + 2.0 * REACH);
        let edges = (near(x, r.x, r.right()), near(y, r.y, r.bottom()));
        if !all.contains(x, y) || edges == (0, 0) {
            return false;
        }
        self.drag = DragState::Widget(Drag::Resize(Resize {
            index,
            edges,
            start: (x, y),
            d: (0.0, 0.0),
            rect: r,
            steps: (0, 0),
            before: self.saved_layout.clone(),
            moved: false,
        }));
        true
    }

    /// The size after `by` more cells at the held edges, and how many of them it went.
    fn sized(&self, i: usize, edges: (i32, i32), by: (i32, i32)) -> Option<(Block, (i32, i32))> {
        let mut b = self.grid_bounds();
        let w = self.saved_layout.widgets.get(i)?;
        let now = b.blocks.get_mut(i)?.take()?;
        let page = now.cell.col / PAGE_COLS;
        let least = self.spans(&b, page, w.kind.sizes().1);
        let (cols, rows) = b.page_size(page);
        let (col, w, dx) = stretch((now.cell.col % PAGE_COLS) as i32, now.cols as i32, edges.0, by.0, least.0 as i32, cols as i32);
        let (row, h, dy) = stretch(now.cell.row as i32, now.rows as i32, edges.1, by.1, least.1 as i32, rows as i32);
        let block = Block { cell: GridCell { col: page * PAGE_COLS + col as u32, row: row as u32 }, cols: w as u32, rows: h as u32 };
        ((dx, dy) != (0, 0) && b.fits(block)).then_some((block, (dx, dy)))
    }

    /// Where the icons go when widget `i` covers `block`, from how they lay `before`.
    fn room_for(&self, i: usize, block: Block, before: &SavedLayout) -> Option<HashMap<usize, GridCell>> {
        let mut b = self.grid_bounds();
        b.blocks[i] = None;
        let names: Vec<String> = self.entries.iter().map(|e| e.name.clone()).collect();
        let places = layout_desktop_icons(&names, before, &b).into_iter().map(|p| p.cell).enumerate().collect();
        displace(&b, &places, block)
    }

    fn one_step(&self, edge: (i32, i32), grows: bool) -> Option<(Block, HashMap<usize, GridCell>)> {
        let i = self.widgets.frame?;
        let k = if grows { 1 } else { -1 };
        let (block, _) = self.sized(i, edge, (edge.0 * k, edge.1 * k))?;
        Some((block, self.room_for(i, block, &self.saved_layout)?))
    }

    fn size_becomes(&mut self, i: usize, block: Block, before: &SavedLayout) -> bool {
        let Some(room) = self.room_for(i, block, before) else { return false };
        self.others_move(Instant::now(), |s| {
            s.saved_layout.positions = before.positions.clone();
            s.give_places(room);
            s.saved_layout.widgets[i].block = block;
            s.recompute_layout();
        });
        self.actions.borrow_mut().push(DesktopAction::OverPlace);
        true
    }

    fn resize_goes_on(&mut self) {
        let DragState::Widget(Drag::Resize(z)) = &self.drag else { return };
        let z = z.clone();
        let b = self.grid_bounds();
        let part = |d: f32, cell: f32, gone: i32| steps(d / cell - gone as f32);
        let by = (part(z.d.0, b.cell_w + b.gap_x, z.steps.0), part(z.d.1, b.cell_h + b.gap_y, z.steps.1));
        if by == (0, 0) {
            return;
        }
        // At a corner one way may be closed and the other not.
        for by in [by, (by.0, 0), (0, by.1)] {
            let Some((block, went)) = self.sized(z.index, z.edges, by) else { continue };
            if self.size_becomes(z.index, block, &z.before) {
                if let DragState::Widget(Drag::Resize(z)) = &mut self.drag {
                    z.steps = (z.steps.0 + went.0, z.steps.1 + went.1);
                }
                return;
            }
        }
    }

    fn resize_ends(&mut self, z: Resize) {
        self.drag = DragState::None;
        if z.moved {
            if self.saved_layout != z.before {
                let _ = self.saved_layout.save(&self.desktop_path);
            }
        } else if z.edges.0 == 0 || z.edges.1 == 0 {
            // A tap on the dot of an edge shows the buttons.
            self.widgets.buttons = Some(z.edges);
        }
        self.push_items_to_slint();
        self.adapter.request_redraw_now();
    }
}

fn edge_middle(r: RectF, edge: (i32, i32)) -> (f32, f32) {
    let (cx, cy) = r.center();
    (cx + edge.0 as f32 * r.w / 2.0, cy + edge.1 as f32 * r.h / 2.0)
}

/// Previous, play and next at the right side of the player (the same numbers in the picture).
fn song_button(r: RectF, x: f32, y: f32) -> Option<usize> {
    // The widget is drawn 4 inside its place.
    let from = r.right() - 16.0 - 3.0 * 44.0;
    let n = ((y - r.center().1).abs() <= 24.0 && x >= from && x < from + 132.0).then(|| ((x - from) / 44.0) as usize)?;
    if r.w - 8.0 >= 270.0 { Some(n) } else { (n == 2).then_some(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;

    fn at(col: u32, row: u32) -> GridCell {
        GridCell { col, row }
    }

    /// A phone with `n` files.
    fn phone(tag: &str, n: usize) -> (PathBuf, DesktopLayer) {
        let dir = std::env::temp_dir().join(format!("favor-widgets-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut settings = Settings::default();
        settings.session.user_name = "Tester".into();
        settings.appearance.animations = false;
        settings.desktop.greeting = false;
        settings.desktop.tablet_mode = true;
        let desk = desktop_dir(&dir, "Tester");
        fs::create_dir_all(&desk).unwrap();
        for i in 0..n {
            fs::write(desk.join(format!("f{i:02}.txt")), "x").unwrap();
        }
        let mut l = DesktopLayer::new_software(432, 900, 1.0, &dir, &settings).unwrap();
        (l.touch, l.home) = (true, true);
        l.set_store_dir(dir.join("store"));
        l.refresh_icons();
        l.take_actions();
        assert!(l.is_paged() && l.grid_bounds().cols() >= 4, "{:?}", l.grid_bounds());
        (dir, l)
    }

    fn put(l: &mut DesktopLayer, kind: Kind, cell: GridCell, cols: u32, rows: u32) {
        l.saved_layout.widgets.push(Widget { kind, block: Block { cell, cols, rows } });
        l.recompute_layout();
    }

    fn drag(l: &mut DesktopLayer, from: (f32, f32), to: (f32, f32)) {
        l.on_pointer_motion(from.0, from.1);
        l.on_pointer_button(LEFT, true, false);
        for i in 1..=8 {
            let k = i as f32 / 8.0;
            l.on_pointer_motion(from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k);
        }
        l.on_pointer_button(LEFT, false, false);
    }

    fn nothing_lies_under_widgets(l: &DesktopLayer) {
        let b = l.grid_bounds();
        for p in &l.placed {
            assert!(!b.blocks.iter().flatten().any(|w| w.contains(p.cell)), "{} under a widget", p.name);
        }
        let cells: HashSet<_> = l.placed.iter().map(|p| p.cell).collect();
        assert_eq!(cells.len(), l.placed.len(), "two in one place");
    }

    #[test]
    fn a_widget_is_written_and_read() {
        let w = Widget { kind: Kind::Calendar, block: Block { cell: at(102, 3), cols: 2, rows: 3 } };
        let saved = SavedLayout { widgets: vec![w], ..Default::default() };
        assert_eq!(SavedLayout::parse_toml(&saved.to_toml()), saved);
        for bad in ["", "calendar 1 2 3", "calendar 1 2 0 1", "calendar 1 2 200 1", "weather 0 0 1 1", "calendar -1 0 1 1"] {
            assert_eq!(Widget::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_edge_goes_two_thirds_of_a_cell_first() {
        assert_eq!([steps(0.66), steps(0.67), steps(-0.7), steps(1.6)], [0, 1, -1, 2]);
        assert_eq!(stretch(1, 2, 1, 5, 1, 4), (1, 3, 1));
        assert_eq!(stretch(1, 2, 1, -5, 1, 4), (1, 1, -1));
        assert_eq!(stretch(1, 2, -1, -3, 1, 4), (0, 3, -1));
        assert_eq!(stretch(1, 2, -1, 3, 1, 4), (2, 1, 1));
    }

    #[test]
    fn a_widget_is_carried_and_the_icons_make_room() {
        let (dir, mut l) = phone("carry", 6);
        put(&mut l, Kind::Analog, at(0, 3), 2, 2);
        nothing_lies_under_widgets(&l);
        let (from, to) = (l.widget_place(0).unwrap(), l.grid_bounds().cell_rect(at(0, 0)));
        let start = from.center();
        drag(&mut l, start, (start.0 + to.x - from.x, start.1 + to.y - from.y));
        assert_eq!(l.widgets()[0].block, Block { cell: at(0, 0), cols: 2, rows: 2 });
        nothing_lies_under_widgets(&l);
        assert!(l.placed.iter().all(|p| p.cell.col < PAGE_COLS), "the page had room");
        assert_eq!(SavedLayout::load(&l.desktop_path).widgets, l.widgets());
        // What was put down has the frame; Back takes it away.
        assert!(l.has_open());
        l.close_open();
        assert!(!l.has_open());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_frame_changes_the_size_and_icons_come_back() {
        let (dir, mut l) = phone("size", 3);
        put(&mut l, Kind::Analog, at(0, 1), 1, 1);
        let before: Vec<_> = l.placed.iter().map(|p| p.cell).collect();
        let r = l.widget_place(0).unwrap();
        let (cx, cy) = r.center();
        l.on_pointer_motion(cx, cy);
        l.on_pointer_button(RIGHT, true, false);
        l.on_pointer_button(RIGHT, false, false);
        l.on_pointer_leave();
        assert!(l.has_open() && l.take_actions().is_empty(), "a frame, no menu");
        // Up over the first row and back again with one finger: everybody lies as before.
        let step = l.grid_bounds().cell_h + l.grid_bounds().gap_y;
        l.on_pointer_motion(cx, r.y);
        l.on_pointer_button(LEFT, true, false);
        assert!(l.holds_finger());
        l.on_pointer_motion(cx, r.y - step * 0.6);
        assert_eq!(l.widgets()[0].block.rows, 1);
        l.on_pointer_motion(cx, r.y - step * 0.9);
        assert_eq!(l.widgets()[0].block, Block { cell: at(0, 0), cols: 1, rows: 2 });
        nothing_lies_under_widgets(&l);
        l.on_pointer_motion(cx, r.y);
        l.on_pointer_button(LEFT, false, false);
        assert_eq!(l.widgets()[0].block, Block { cell: at(0, 1), cols: 1, rows: 1 });
        assert_eq!(l.placed.iter().map(|p| p.cell).collect::<Vec<_>>(), before);
        // A tap on the right dot, then on the plus beyond it.
        l.on_pointer_motion(r.right(), cy);
        l.on_pointer_button(LEFT, true, false);
        l.on_pointer_button(LEFT, false, false);
        l.on_pointer_motion(r.right() + 24.0, cy);
        l.on_pointer_button(LEFT, true, false);
        l.on_pointer_button(LEFT, false, false);
        assert_eq!(l.widgets()[0].block.cols, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_removed_widget_comes_back() {
        let (dir, mut l) = phone("remove", 2);
        put(&mut l, Kind::Digital, at(0, 2), 3, 2);
        let was = l.widgets()[0];
        let start = l.widget_place(0).unwrap().center();
        l.on_pointer_motion(start.0, start.1);
        l.on_pointer_button(LEFT, true, false);
        l.on_pointer_motion(start.0, start.1 - 30.0);
        let to = l.target_rect(DropPlace::Remove).expect("a place that removes it").center();
        assert!(l.target_rect(DropPlace::Uninstall).is_none());
        l.on_pointer_motion(to.0, to.1);
        l.on_pointer_button(LEFT, false, false);
        assert!(l.widgets().is_empty());
        let (_, undo) = l.snack_rects().expect("says so");
        l.on_pointer_motion(undo.center().0, undo.center().1);
        l.on_pointer_button(LEFT, true, false);
        l.on_pointer_button(LEFT, false, false);
        assert_eq!(l.widgets(), [was]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_list_adds_by_a_button_and_by_hand() {
        let (dir, mut l) = phone("list", 2);
        l.open_picker();
        assert!(l.is_picker_open() && !l.has_pages());
        let tap = |l: &mut DesktopLayer, r: RectF| {
            l.on_pointer_motion(r.center().0, r.center().1);
            l.on_pointer_button(LEFT, true, false);
            l.on_pointer_button(LEFT, false, false);
        };
        let (_, button) = l.picker_card(Kind::Calendar).unwrap();
        tap(&mut l, button);
        assert!(l.widgets().is_empty(), "the first tap shows the button");
        tap(&mut l, button);
        assert!(!l.is_picker_open());
        assert_eq!(l.widgets().len(), 1);
        nothing_lies_under_widgets(&l);
        // Without a rest the card is not taken.
        l.open_picker();
        let from = l.picker_card(Kind::Music).unwrap().0.center();
        drag(&mut l, from, (216.0, 500.0));
        assert_eq!(l.widgets().len(), 1);
        l.on_pointer_motion(from.0, from.1);
        l.on_pointer_button(RIGHT, true, false);
        l.on_pointer_button(RIGHT, false, false);
        drag(&mut l, from, (216.0, 500.0));
        assert!(!l.is_picker_open());
        assert_eq!(l.widgets().iter().map(|w| w.kind).collect::<Vec<_>>(), [Kind::Calendar, Kind::Music]);
        nothing_lies_under_widgets(&l);
        // Beside the list: it closes.
        l.open_picker();
        l.on_pointer_motion(2.0, 40.0);
        l.on_pointer_button(LEFT, true, false);
        assert!(!l.is_picker_open());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_page_sends_a_widget_to_the_next_one() {
        let (dir, mut l) = phone("full", 40);
        let pages = l.placed.iter().map(|p| p.cell.col / PAGE_COLS).max().unwrap();
        l.add_widget(Kind::Calendar);
        assert!(l.widgets()[0].block.cell.col / PAGE_COLS >= pages);
        assert_eq!(l.page(), l.widgets()[0].block.cell.col / PAGE_COLS, "it is shown");
        nothing_lies_under_widgets(&l);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turned_screen_seats_widgets_and_gives_the_places_back() {
        let (dir, mut l) = phone("turn", 5);
        put(&mut l, Kind::Calendar, at(1, 2), 3, 3);
        let was = l.widgets().to_vec();
        l.resize(900, 432, 1.0);
        nothing_lies_under_widgets(&l);
        assert!(l.widget_place(0).is_some());
        l.resize(432, 900, 1.0);
        assert_eq!(l.widgets(), was);
        assert_eq!(l.grid_bounds().blocks[0], Some(was[0].block));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_tap_opens_and_the_player_has_its_buttons() {
        let (dir, mut l) = phone("tap", 1);
        put(&mut l, Kind::Music, at(0, 2), 4, 1);
        l.set_player(Some(&Player::sample()));
        let r = l.widget_place(0).unwrap();
        let mut tap = |x: f32| {
            l.on_pointer_motion(x, r.center().1);
            l.on_pointer_button(LEFT, true, false);
            l.on_pointer_button(LEFT, false, false);
            match &l.take_actions()[..] {
                [DesktopAction::Player { command, .. }] => command.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!([tap(r.right() - 122.0), tap(r.right() - 78.0), tap(r.right() - 34.0), tap(r.x + 40.0)], ["previous", "toggle", "next", "raise"]);
        let narrow = RectF { w: 200.0, ..r };
        let y = r.center().1;
        assert_eq!([song_button(narrow, narrow.right() - 34.0, y), song_button(narrow, narrow.right() - 78.0, y)], [Some(1), None]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_mouse_desktop_has_no_widgets() {
        let (dir, mut l) = phone("mouse", 4);
        put(&mut l, Kind::Analog, at(0, 0), 2, 2);
        (l.touch, l.home) = (false, false);
        l.recompute_layout();
        assert!(l.grid_bounds().blocks.iter().all(Option::is_none));
        assert_eq!(l.widgets.model.row_count(), 0);
        assert!(l.widget_at(60.0, 60.0).is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
