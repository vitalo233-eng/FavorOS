//! "Capture more" on the card of a screenshot: the program under it is scrolled, a picture is
//! taken of each part, and all of them make one long picture for the person to crop.
//!
//! The order of things is ported from the Android Open Source Project (Apache License 2.0),
//! SystemUI `ScrollCaptureController`: up first, but no more than 0.4 of the wanted height, then
//! down; whoever meets an end takes the rest on the other side; three pages in all. There the
//! program draws the parts itself when asked. Programs here cannot be asked, so they are scrolled
//! as with a wheel, and how far they went is seen in the pictures (`stitch`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::input::{Axis, AxisSource, InputBackend, InputEvent};
use smithay::backend::renderer::element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::Texture;
use smithay::input::pointer::{AxisFrame, MotionEvent};
use smithay::output::Output;
use smithay::reexports::calloop::channel::{channel, Event};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Buffer as BufferCoord, Logical, Point, Rectangle, Scale, Size, Transform, SERIAL_COUNTER};

use crate::render::{FavorRenderer, OutputRenderElements};
use crate::screenshot::{CaptureResult, Shot};
use crate::shell::WindowRenderElement;
use crate::state::{Backend, FavorState};

pub mod stitch;
use stitch::{Area, Moved, Pic, Rows, Tile};

/// `MAX_PAGES_DEFAULT` and `IDEAL_PORTION_ABOVE`.
const PAGES: f32 = 3.0;
const ABOVE: f32 = 0.4;
/// A part of the page scrolled at once; the rest shows how far it went.
const STEP: f32 = 0.5;
/// The first one is small: nobody knows yet how far this program goes for so much of the wheel.
const TRY: f32 = 0.1;
/// Before the first look, between looks, and how many looks a program gets to come to rest.
const DRAWS: Duration = Duration::from_millis(90);
const AGAIN: Duration = Duration::from_millis(45);
const LOOKS: u32 = 14;
/// No longer than this, whatever happens.
const LONGEST: Duration = Duration::from_secs(12);
/// The shade over the still picture comes and goes.
const FADE: f32 = 0.2;
const SHADE: f32 = 0.4;

/// The name of these pictures in the queue: they go into no file.
pub(crate) const PATH: &str = "favor-long-shot";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Up,
    Down,
    /// To a picture that is there already, and then this way.
    Back(bool),
    /// To where it was, and it is done.
    Home,
}

/// Where to go next, in pixels of the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    way: Way,
    /// The highest and the lowest place there is a picture of; the start is 0.
    from: i32,
    to: i32,
    page: i32,
    /// There is nothing further above, below.
    top: bool,
    end: bool,
}

impl Plan {
    fn new(page: i32) -> Self {
        Self { way: Way::Up, from: 0, to: 0, page, top: false, end: false }
    }

    fn height(&self) -> i32 {
        self.to - self.from + self.page
    }

    /// The program is at `at`; `stuck`: it has not moved. Gives the place to go to.
    fn next(&mut self, at: i32, stuck: bool) -> i32 {
        self.from = self.from.min(at);
        self.to = self.to.max(at);
        match self.way {
            Way::Up if stuck => self.top = true,
            Way::Down if stuck => self.end = true,
            Way::Back(up) => self.way = if up { Way::Up } else { Way::Down },
            _ => {}
        }
        let want = (self.page as f32 * PAGES) as i32;
        if self.height() >= want || (self.top && self.end) {
            self.way = Way::Home;
            return 0;
        }
        // Enough above, unless there is nothing more below.
        let above = -self.from + self.page;
        if self.way == Way::Up && (self.top || (!self.end && above as f32 >= want as f32 * ABOVE)) {
            self.way = Way::Down;
            if at != self.to {
                self.way = Way::Back(false);
                return self.to;
            }
        }
        if self.way == Way::Down && self.end {
            self.way = Way::Up;
            if at != self.from {
                self.way = Way::Back(true);
                return self.from;
            }
        }
        let step = (self.page as f32 * STEP) as i32;
        let left = (want - self.height()).clamp(16, step);
        if self.way == Way::Up { at - left } else { at + left }
    }
}

struct Seen {
    pic: Pic,
    rows: Rows,
}

pub struct LongShot {
    window: u64,
    output: String,
    /// The window on its monitor, and the place the wheel turns over.
    rect: Rectangle<i32, Logical>,
    at: Point<f64, Logical>,
    pointer: Point<f64, Logical>,
    scale: f64,
    original: PathBuf,
    since: Instant,
    cover: Option<MemoryRenderBuffer>,
    shade: SolidColorBuffer,
    /// What there is, the first one first; the rows of each to compare with.
    tiles: Vec<(Tile, Rows)>,
    area: Option<Area>,
    plan: Plan,
    /// Where it should come to, and from which of the tiles that is seen.
    goal: i32,
    /// Where it is.
    here: i32,
    /// Pixels it goes for one of the wheel.
    gain: Option<f32>,
    /// How often that was seen: the first time the text may have ended on the way.
    seen: u32,
    turned: f32,
    /// All of it together, and that part of it the program followed.
    wheel: f32,
    went: f32,
    corrected: u32,
    last: Option<Rows>,
    looks: u32,
    turn: u32,
    leaving: Option<Instant>,
}

impl std::fmt::Debug for LongShot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LongShot({:?}, {} tiles)", self.plan, self.tiles.len())
    }
}

impl LongShot {
    /// The shade over the picture is still coming, or going.
    pub(crate) fn fades(&self) -> bool {
        self.leaving.unwrap_or(self.since).elapsed().as_secs_f32() < FADE + 0.05
    }

    fn shown(&self, animate: bool) -> f32 {
        let part = |t: Instant| if animate { (t.elapsed().as_secs_f32() / FADE).min(1.0) } else { 1.0 };
        self.leaving.map_or_else(|| part(self.since), |t| 1.0 - part(t))
    }

    /// The picture whose place is the nearest to where it should be now.
    fn nearest(&self) -> usize {
        self.tiles.iter().enumerate().min_by_key(|(_, t)| (t.0.at - self.goal).abs()).map_or(0, |(i, _)| i)
    }
}

/// What the thread that compares found.
struct Compared {
    turn: u32,
    seen: Seen,
    /// It has drawn the same twice.
    rests: bool,
    moved: Option<Moved>,
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The window a taken screenshot could go on in.
    pub(crate) fn long_shot_window(&self, output_name: &str) -> Option<u64> {
        let w = self.wm.window_by_id(self.wm.active_window_id?)?;
        let output = self.space.outputs().find(|o| o.name() == output_name)?;
        let geo = self.space.output_geometry(output)?;
        let shell = &self.builtin_shell;
        let covered = shell.is_overview_open() || shell.is_control_center_open() || shell.is_calendar_open();
        (!covered && !w.minimized && w.pip.is_none() && w.workspace == self.wm.workspaces.active() && geo.overlaps(w.frame_rect())).then_some(w.id)
    }

    /// How far the wheel is turned by now; none: nothing is being taken.
    pub fn long_shot_wheel(&self) -> Option<f32> {
        self.builtin_shell.long_shot.as_ref().filter(|l| l.leaving.is_none()).map(|l| l.wheel)
    }

    pub fn begin_long_shot(&mut self, window: u64, output_name: &str, original: PathBuf) {
        if self.builtin_shell.long_shot.is_some() || self.is_session_locked() || self.pointer.is_grabbed() {
            return;
        }
        let Some(output) = self.space.outputs().find(|o| o.name() == output_name).cloned() else { return };
        let (Some(geo), Some(rect)) = (self.space.output_geometry(&output), self.wm.window_by_id(window).map(|w| w.frame_rect())) else { return };
        let Some(seen) = rect.intersection(geo) else { return };
        let at = Point::from((f64::from(seen.loc.x) + f64::from(seen.size.w) / 2.0, f64::from(seen.loc.y) + f64::from(seen.size.h) / 2.0));
        self.builtin_shell.long_shot = Some(LongShot {
            window,
            output: output_name.to_string(),
            rect: Rectangle::new(rect.loc - geo.loc, rect.size),
            at,
            pointer: self.pointer.current_location(),
            scale: output.current_scale().fractional_scale(),
            original,
            since: Instant::now(),
            cover: None,
            shade: SolidColorBuffer::new(rect.size, [0.0, 0.0, 0.0, SHADE]),
            tiles: Vec::new(),
            area: None,
            plan: Plan::new(1),
            goal: 0,
            here: 0,
            gain: None,
            seen: 0,
            turned: 0.0,
            wheel: 0.0,
            went: 0.0,
            corrected: 0,
            last: None,
            looks: 0,
            turn: 0,
            leaving: None,
        });
        self.long_shot_looks(Duration::ZERO);
    }

    fn long_shot_point(&mut self, at: Point<f64, Logical>) {
        let time = self.clock.now().as_millis();
        let under = self.surface_under(at);
        let pointer = self.pointer.clone();
        pointer.motion(self, under, &MotionEvent { location: at, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
    }

    /// A picture of the window is wanted, after `wait`.
    fn long_shot_looks(&mut self, wait: Duration) {
        let Some(l) = self.builtin_shell.long_shot.as_mut() else { return };
        // Counted on through all the screenshots: a timer of one before must not end this one.
        static TURNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let turn = TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        l.turn = turn;
        let _ = self.handle.insert_source(Timer::from_duration(wait), move |_, _, state| {
            if let Some((window, output)) = state.builtin_shell.long_shot.as_ref().filter(|l| l.turn == turn && l.leaving.is_none()).map(|l| (l.window, l.output.clone())) {
                let _ = state.screenshots.enqueue_user(PathBuf::from(PATH), &[output], None, Some(window), false, None);
                state.mark_dirty();
            }
            TimeoutAction::Drop
        });
        // A monitor that went dark or a window that is gone: no picture comes.
        let _ = self.handle.insert_source(Timer::from_duration(wait + Duration::from_secs(2)), move |_, _, state| {
            if state.builtin_shell.long_shot.as_ref().is_some_and(|l| l.turn == turn && l.leaving.is_none()) {
                state.long_shot_ends();
            }
            TimeoutAction::Drop
        });
    }

    /// Takes those of the pictures that are for this out of the others.
    pub(crate) fn long_shot_takes(&mut self, results: &[CaptureResult]) -> Vec<CaptureResult> {
        let (mine, others): (Vec<_>, Vec<_>) = results.iter().cloned().partition(|(p, _)| p == Path::new(PATH));
        if let Some((_, result)) = mine.into_iter().next() {
            self.screenshots.forget(Path::new(PATH));
            match result {
                Ok(shot) => self.long_shot_sees(shot),
                Err(err) => {
                    tracing::debug!(%err, "no picture for the long screenshot");
                    self.long_shot_ends();
                }
            }
        }
        others
    }

    fn long_shot_sees(&mut self, shot: Shot) {
        let Some(l) = self.builtin_shell.long_shot.as_mut().filter(|l| l.leaving.is_none()) else { return };
        let (turn, last, goal) = (l.turn, l.last.clone(), l.goal);
        let of = l.nearest();
        let from = l.tiles.get(of).map(|(t, r)| (r.clone(), goal - t.at));
        // The picture of a window has a place for its shadow around it.
        let around = ((shot.width as i32 - (f64::from(l.rect.size.w) * l.scale).round() as i32) / 2).max(0) as usize;
        let (tx, rx) = channel::<Compared>();
        let _ = self.handle.insert_source(rx, |event, _, state| {
            if let Event::Msg(c) = event {
                state.long_shot_compared(c);
            }
        });
        std::thread::spawn(move || {
            let pic = Pic { w: shot.width as usize, h: shot.height as usize, rgba: shot.rgba }.inner(around);
            let rows = Rows::of(&pic);
            let rests = last.is_some_and(|l| stitch::moved(&l, &rows, 0) == Moved::No);
            let moved = from.map(|(r, near)| stitch::moved(&r, &rows, near));
            let _ = tx.send(Compared { turn, seen: Seen { pic, rows }, rests, moved });
        });
    }

    fn long_shot_compared(&mut self, c: Compared) {
        let Some(l) = self.builtin_shell.long_shot.as_mut().filter(|l| l.turn == c.turn && l.leaving.is_none()) else { return };
        let late = l.since.elapsed() > LONGEST;
        let Some(moved) = c.moved else {
            // The first one: it stays before the eyes while the program scrolls.
            let Seen { pic, rows } = c.seen;
            let size = Size::<i32, BufferCoord>::from((pic.w as i32, pic.h as i32));
            l.cover = Some(MemoryRenderBuffer::from_slice(&pic.rgba, Fourcc::Abgr8888, size, 1, Transform::Normal, None));
            l.plan = Plan::new(pic.h as i32);
            l.tiles.push((Tile { at: 0, pic }, rows));
            let at = l.at;
            self.long_shot_point(at);
            self.long_shot_goes(0, false);
            return;
        };
        let was = l.here;
        let base = l.tiles[l.nearest()].0.at;
        // It stands still, but perhaps it has not begun yet.
        let idle = l.turned != 0.0 && l.looks < 6 && moved == Moved::No && base == was;
        if (!c.rests || idle) && l.looks < LOOKS && !late {
            l.looks += 1;
            l.last = Some(c.seen.rows);
            self.long_shot_looks(AGAIN);
            return;
        }
        let new = match moved {
            Moved::No => Some(base),
            Moved::By(d, area) => {
                l.area = Some(l.area.map_or(area, |a| a.with(area)));
                Some(base + d)
            }
            Moved::Lost => None,
        };
        if l.plan.way == Way::Home {
            // Whether it is exactly where it was: again, if not.
            if let Some(off) = new.filter(|at| *at != 0 && !late && l.corrected < 3) {
                l.here = off;
                l.corrected += 1;
                self.long_shot_turns(0);
                return;
            }
            self.long_shot_done();
            return;
        }
        let Some(at) = new.filter(|_| !late) else {
            // Something else is there now: what there is until here is enough.
            l.plan.way = Way::Home;
            l.here = new.unwrap_or(l.goal);
            self.long_shot_turns(0);
            return;
        };
        if at != was && l.turned != 0.0 {
            let gain = ((at - was) as f32 / l.turned).clamp(0.05, 40.0);
            l.gain = Some(l.gain.map_or(gain, |g| g.max(gain)));
            l.seen += 1;
            l.went += l.turned;
        }
        if let Some(a) = l.area {
            l.plan.page = a.height() as i32;
        }
        l.here = at;
        if l.tiles.iter().all(|(t, _)| t.at != at) {
            l.tiles.push((Tile { at, pic: c.seen.pic }, c.seen.rows));
        }
        self.long_shot_goes(at, at == was);
    }

    fn long_shot_goes(&mut self, at: i32, stuck: bool) {
        let Some(l) = self.builtin_shell.long_shot.as_mut() else { return };
        let mut to = l.plan.next(at, stuck);
        if l.seen < 2 && matches!(l.plan.way, Way::Up | Way::Down) {
            let small = (l.plan.page as f32 * TRY).max(24.0) as i32;
            to = if l.plan.way == Way::Up { at - small } else { at + small };
        }
        self.long_shot_turns(to);
    }

    /// Turns the wheel so that the program comes to `to`.
    fn long_shot_turns(&mut self, to: i32) {
        let Some(l) = self.builtin_shell.long_shot.as_mut() else { return };
        l.goal = to;
        l.last = None;
        l.looks = 0;
        let mut by = (to - l.here) as f32 / l.gain.unwrap_or(l.scale as f32);
        // The way back is exactly as long as the way there was.
        if l.plan.way == Way::Home && l.corrected == 0 {
            by = -l.went;
        }
        l.turned = by;
        l.wheel += by;
        if by == 0.0 {
            self.long_shot_looks(Duration::ZERO);
            return;
        }
        let frame = AxisFrame::new(self.clock.now().as_millis()).source(AxisSource::Continuous).value(Axis::Vertical, f64::from(by));
        let pointer = self.pointer.clone();
        pointer.axis(self, frame);
        pointer.frame(self);
        self.long_shot_looks(DRAWS);
    }

    /// The program is back where it was: the pictures are joined and shown for cropping.
    fn long_shot_done(&mut self) {
        let Some(l) = self.builtin_shell.long_shot.as_mut() else { return };
        let tiles: Vec<Tile> = std::mem::take(&mut l.tiles).into_iter().map(|(t, _)| t).collect();
        let (area, original) = (l.area, l.original.clone());
        self.long_shot_ends();
        let (tx, rx) = channel::<Option<(PathBuf, (f32, f32))>>();
        let _ = self.handle.insert_source(rx, move |event, _, state| {
            if let Event::Msg(Some((path, (from, to)))) = event {
                let argv = ["favor-capture", "--long", &path.to_string_lossy(), &format!("{from:.5}"), &format!("{to:.5}"), &original.to_string_lossy()].map(String::from);
                state.builtin_shell.long_shot_made = Some(path);
                state.spawn_shell_command(&argv);
            }
        });
        let owner = self.long_shot_owner();
        std::thread::spawn(move || {
            let _ = tx.send(saved(tiles, area, owner));
        });
    }

    fn long_shot_owner(&self) -> Option<u32> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(favor_config::user_home()).ok().map(|m| m.uid())
    }

    /// Away with the still picture.
    fn long_shot_ends(&mut self) {
        let Some(l) = self.builtin_shell.long_shot.as_mut().filter(|l| l.leaving.is_none()) else { return };
        l.leaving = Some(Instant::now());
        l.tiles.clear();
        let at = l.pointer;
        self.screenshots.forget(Path::new(PATH));
        self.long_shot_point(at);
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_secs_f32(FADE + 0.05)), |_, _, state| {
            state.builtin_shell.long_shot = None;
            state.mark_dirty();
            TimeoutAction::Drop
        });
        self.mark_dirty();
    }

    /// Hands off the program while it is scrolled.
    pub(crate) fn long_shot_keeps<I: InputBackend>(&self, event: &InputEvent<I>) -> bool {
        self.builtin_shell.long_shot.as_ref().is_some_and(|l| l.leaving.is_none())
            && matches!(
                event,
                InputEvent::TouchDown { .. }
                    | InputEvent::PointerMotion { .. }
                    | InputEvent::PointerMotionAbsolute { .. }
                    | InputEvent::PointerButton { .. }
                    | InputEvent::PointerAxis { .. }
            )
    }
}

fn saved(tiles: Vec<Tile>, area: Option<Area>, owner: Option<u32>) -> Option<(PathBuf, (f32, f32))> {
    let whole = |p: &Pic| Area { top: 0, bottom: p.h, left: 0, right: p.w };
    let first = &tiles.first()?.pic;
    // It has not moved at all: what is seen can be cropped.
    let (pic, (from, to)) = area.and_then(|a| stitch::join(&tiles, a)).or_else(|| stitch::join(&tiles[..1], whole(first)))?;
    let path = crate::screenshot::program_shot_path().unwrap_or_else(|| std::env::temp_dir().join(format!("{PATH}-{}.png", std::process::id())));
    if let Err(err) = crate::screenshot::save_rgba_png(&path, pic.w as u32, pic.h as u32, &pic.rgba) {
        tracing::warn!(%err, "the long screenshot is not saved");
        return None;
    }
    if owner.is_some() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::os::unix::fs::chown(&path, owner, None);
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400));
    }
    Some((path, (from as f32 / pic.h as f32, to as f32 / pic.h as f32)))
}

/// The still picture over the window, from the front to the back.
pub fn long_shot_elements<R>(long: Option<&LongShot>, output: &Output, animate: bool, renderer: &mut R) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let mut elements = Vec::new();
    let Some((l, cover)) = long.filter(|l| l.output == output.name()).and_then(|l| Some((l, l.cover.as_ref()?))) else { return elements };
    let scale = Scale::from(output.current_scale().fractional_scale());
    let k = l.shown(animate);
    let loc = l.rect.loc.to_physical_precise_round(scale);
    elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(&l.shade, loc, scale, k, Kind::Unspecified)));
    let alpha = if l.leaving.is_some() { k } else { 1.0 };
    let at = l.rect.loc.to_f64().to_physical(scale);
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(renderer, at, cover, Some(alpha), None, Some(l.rect.size), Kind::Unspecified) {
        elements.push(OutputRenderElements::Memory(e));
    }
    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Goes where it is told between the ends of a text.
    fn run(ends: (i32, i32)) -> (Plan, usize) {
        let mut plan = Plan::new(1000);
        let (mut at, mut stuck, mut steps) = (0, false, 0);
        loop {
            let to = plan.next(at, stuck);
            if plan.way == Way::Home {
                return (plan, steps);
            }
            steps += 1;
            assert!(steps < 20);
            let now = to.clamp(ends.0, ends.1);
            assert!((now - at).abs() <= 500 || matches!(plan.way, Way::Back(_)));
            stuck = now == at;
            at = now;
        }
    }

    #[test]
    fn it_takes_three_pages_around_the_start() {
        // In the middle of a long text: a little above, the rest below.
        let (p, _) = run((-9000, 9000));
        assert_eq!((p.from, p.height()), (-500, 3000));
        // At its beginning and at its end.
        let (p, _) = run((0, 9000));
        assert_eq!((p.from, p.to), (0, 2000));
        let (p, _) = run((-9000, 0));
        assert_eq!((p.from, p.to), (-2000, 0));
        // Not much there is, or nothing.
        let (p, _) = run((-300, 200));
        assert_eq!((p.from, p.to), (-300, 200));
        assert_eq!(run((0, 0)).1, 2);
    }
}
