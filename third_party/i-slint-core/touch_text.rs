// FavorOS: text under a finger, as in Android.
//
// The behaviour and the measures are those of the Android Open Source Project
// (frameworks/base: android.widget.Editor, com.android.internal.widget.floatingtoolbar),
// Copyright (C) The Android Open Source Project, Apache License 2.0; the code is our own.
//
//! A tap puts the cursor and a handle under it, a resting finger selects a word; the selection
//! has a handle at each end and a toolbar (Cut, Copy, Paste, Select all) over it. While a handle
//! is dragged, the line under the finger is shown larger above it. All of this is drawn over the
//! window and takes its touches before the items do. A mouse knows nothing of it.

use crate::api::Window;
use crate::graphics::{Brush, Color, FontRequest};
use crate::input::MouseEvent;
use crate::item_rendering::{
    CachedRenderingData, HasFont, ItemRenderer, PlainOrStyledText, RenderBorderRectangle,
    RenderString, RenderText,
};
use crate::item_tree::{ItemRc, ItemWeak};
use crate::items::{
    TextCursorAffinity, TextHorizontalAlignment, TextInput, TextOverflow, TextVerticalAlignment,
    TextWrap,
};
use crate::lengths::{
    LogicalBorderRadius, LogicalLength, LogicalPoint, LogicalRect, LogicalSize, LogicalVector,
};
use crate::timers::{Timer, TimerMode};
use crate::window::{WindowAdapter, WindowInner};
use crate::{Coord, SharedString};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::pin::Pin;
use core::time::Duration;

/// `DELAY_BEFORE_HANDLE_FADES_OUT`
const HANDLE_STAYS: Duration = Duration::from_millis(4000);
const HANDLE: Coord = 22.;
/// `text_handle_min_size`
const HANDLE_TOUCH: Coord = 40.;
/// `floating_toolbar_height`, also of an entry of the list behind the three dots
const BAR: Coord = 48.;
const BUTTON_PADDING: Coord = 22.;
const BUTTON_MIN: Coord = 48.;
const MARGIN_X: Coord = 16.;
const MARGIN_Y: Coord = 8.;
const RADIUS: Coord = 24.;
const TEXT_SIZE: Coord = 14.;
const LENS: (Coord, Coord) = (100., 48.);
/// `default_magnifier_vertical_offset`
const LENS_ABOVE: Coord = 42.;
const ZOOM: Coord = 1.25;
const FADE: f32 = 0.15;
const RESIZE: f32 = 0.25;
/// A finger never rests quite still.
pub(crate) const SLOP: Coord = 8.;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Cut,
    Copy,
    Paste,
    SelectAll,
    More,
    Back,
}

struct Words {
    labels: [SharedString; 4],
    feel: Option<Box<dyn Fn(&str)>>,
    /// Labels are laid out once; a new language must not meet the old ones.
    generation: u32,
}

std::thread_local! {
    static WORDS: RefCell<Words> = RefCell::new(Words {
        labels: ["Cut".into(), "Copy".into(), "Paste".into(), "Select all".into()],
        feel: None,
        generation: 0,
    });
}

/// The words of the toolbar: Cut, Copy, Paste, Select all.
pub fn set_labels(labels: [SharedString; 4]) {
    WORDS.with(|w| {
        let mut w = w.borrow_mut();
        if w.labels != labels {
            w.labels = labels;
            w.generation = (w.generation + 1) % 1_000_000;
        }
    });
}

/// Told when a finger should feel something: `hold` for a selected word, `point` for each step of
/// a handle.
pub fn set_feel(feel: impl Fn(&str) + 'static) {
    WORDS.with(|w| w.borrow_mut().feel = Some(Box::new(feel)));
}

std::thread_local! {
    static BY_FINGER: Cell<bool> = const { Cell::new(false) };
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static ON_TEXT: Cell<bool> = const { Cell::new(false) };
}

/// For a program that is told of fingers as of a mouse (the shell): what the pointer does now is
/// done by a finger. A rest is then watched here, as no backend does.
pub fn set_by_finger(on: bool) -> bool {
    BY_FINGER.replace(on)
}

/// The press that is told next has waited this long already.
pub fn set_waited(waited: Duration) {
    WAITED.set(waited);
}

/// Whether an event is a finger's.
pub(crate) fn is_finger(event: &MouseEvent) -> bool {
    event.is_from_touch() || BY_FINGER.get()
}

/// A finger is on a text field, a handle or the toolbar now: it means the text by resting.
pub fn finger_is_on_text() -> bool {
    ON_TEXT.get()
}

/// `HOLD` of the backend.
const HOLD: Duration = Duration::from_millis(400);

fn feel(what: &str) {
    WORDS.with(|w| {
        if let Some(f) = &w.borrow().feel {
            f(what)
        }
    });
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Which {
    Cursor,
    Start,
    End,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Grip {
    Handle {
        which: Which,
        /// From the finger to the middle of the line it holds.
        to_line: LogicalVector,
        from: LogicalPoint,
        /// The character the finger was over last.
        raw: usize,
        /// Within a word it goes by characters: it went back into it.
        in_word: bool,
        moved: bool,
    },
    Button(Option<usize>),
}

/// The first finger on a field, before it is known what it wants.
#[derive(Clone, Default)]
struct Finger {
    input: ItemWeak,
    at: LogicalPoint,
    /// It drags the cursor.
    drags: bool,
    /// The toolbar comes when it is lifted.
    bar: bool,
}

#[derive(Clone, PartialEq, Debug)]
struct Bar {
    rect: LogicalRect,
    /// Relative to `rect`.
    buttons: Vec<(Action, LogicalRect)>,
    list: bool,
}

#[derive(Clone, PartialEq, Debug)]
struct Placed {
    handles: Vec<(Which, LogicalPoint)>,
    /// The height of the lines the handles stand under.
    line: Coord,
    bar: Option<Bar>,
    /// The middle of what is shown larger, and the middle of the lens.
    lens: Option<(LogicalPoint, LogicalPoint)>,
    accent: Color,
    dark: bool,
    pressed: Option<usize>,
}

impl Placed {
    fn bounds(&self) -> Option<LogicalRect> {
        let handles = self.handles.iter().map(|(which, p)| handle_rect(*which, *p).inflate(8., 8.));
        let bar = self.bar.iter().map(|b| b.rect.inflate(8., 8.));
        let lens = self.lens.iter().map(|(_, at)| lens_rect(*at).inflate(8., 8.));
        handles.chain(bar).chain(lens).reduce(|a, b| a.union(&b))
    }
}

struct Shown {
    input: ItemWeak,
    selection: bool,
    bar: bool,
    list: bool,
    text: SharedString,
}

#[derive(Default)]
pub(crate) struct TouchText {
    finger: RefCell<Finger>,
    shown: RefCell<Option<Shown>>,
    grip: Cell<Option<Grip>>,
    placed: RefCell<Option<Placed>>,
    /// What fades out, since when.
    leaving: RefCell<Option<(Placed, Duration)>>,
    bar_since: Cell<Option<Duration>>,
    /// The toolbar grows into its list and back from here.
    bar_from: Cell<Option<(LogicalRect, Duration)>>,
    hider: Timer,
    rest: Timer,
}

fn handle_rect(which: Which, hotspot: LogicalPoint) -> LogicalRect {
    let (dx, dy) = match which {
        // The corner of a square that stands on its corner is this much above its side.
        Which::Cursor => (-HANDLE / 2., HANDLE * (core::f32::consts::SQRT_2 - 1.) / 2.),
        Which::Start => (-HANDLE, 0.),
        Which::End => (0., 0.),
    };
    LogicalRect::new(hotspot + LogicalVector::new(dx, dy), LogicalSize::new(HANDLE, HANDLE))
}

fn lens_rect(middle: LogicalPoint) -> LogicalRect {
    LogicalRect::new(
        middle - LogicalVector::new(LENS.0 / 2., LENS.1 / 2.),
        LogicalSize::new(LENS.0, LENS.1),
    )
}

fn now(window: &WindowInner) -> Duration {
    crate::animations::Instant::now(window.context()).into()
}

fn progress(since: Duration, now: Duration, length: f32) -> f32 {
    let t = (now.saturating_sub(since).as_secs_f32() / length).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn inner(adapter: &Rc<dyn WindowAdapter>) -> &WindowInner {
    WindowInner::from_pub(adapter.window())
}

/// A line of the toolbar, for the renderers. An `ItemRc` past the last item stands for it in
/// their caches.
struct Label {
    text: SharedString,
    color: Brush,
    owner: ItemRc,
    align: TextHorizontalAlignment,
}

impl Label {
    fn key(&self, action: Action) -> ItemRc {
        let generation = WORDS.with(|w| w.borrow().generation);
        ItemRc::new(self.owner.item_tree().clone(), u32::MAX - 8 * generation - action as u32)
    }
}

impl HasFont for Label {
    fn font_request(self: Pin<&Self>, _: &ItemRc) -> FontRequest {
        let none = LogicalLength::default();
        crate::items::WindowItem::resolved_font_request(
            &self.owner,
            SharedString::default(),
            500,
            LogicalLength::new(TEXT_SIZE),
            none,
            false,
        )
    }
}

impl RenderString for Label {
    fn text(self: Pin<&Self>) -> PlainOrStyledText {
        PlainOrStyledText::Plain(self.text.clone())
    }
}

impl RenderText for Label {
    fn target_size(self: Pin<&Self>) -> LogicalSize {
        LogicalSize::default()
    }
    fn color(self: Pin<&Self>) -> Brush {
        self.color.clone()
    }
    fn alignment(self: Pin<&Self>) -> (TextHorizontalAlignment, TextVerticalAlignment) {
        (self.align, TextVerticalAlignment::Center)
    }
    fn wrap(self: Pin<&Self>) -> TextWrap {
        Default::default()
    }
    fn overflow(self: Pin<&Self>) -> TextOverflow {
        Default::default()
    }
    fn is_markdown(self: Pin<&Self>) -> bool {
        false
    }
}

fn label_of(action: Action) -> SharedString {
    match action {
        Action::More | Action::Back => SharedString::default(),
        a => WORDS.with(|w| w.borrow().labels[a as usize].clone()),
    }
}

struct Plate {
    color: Color,
    radius: LogicalBorderRadius,
}

impl RenderBorderRectangle for Plate {
    fn background(self: Pin<&Self>) -> Brush {
        self.color.into()
    }
    fn border_width(self: Pin<&Self>) -> LogicalLength {
        LogicalLength::default()
    }
    fn border_radius(self: Pin<&Self>) -> LogicalBorderRadius {
        self.radius
    }
    fn border_color(self: Pin<&Self>) -> Brush {
        Brush::default()
    }
}

fn plate(
    renderer: &mut dyn ItemRenderer,
    item: &ItemRc,
    rect: LogicalRect,
    color: Color,
    radius: LogicalBorderRadius,
) {
    renderer.save_state();
    renderer.translate(rect.origin.to_vector());
    let plate = core::pin::pin!(Plate { color, radius });
    renderer.draw_border_rectangle(
        plate.as_ref(),
        item,
        rect.size,
        &CachedRenderingData::default(),
    );
    renderer.restore_state();
}

fn shadow(renderer: &mut dyn ItemRenderer, item: &ItemRc, rect: LogicalRect, radius: Coord) {
    for (grow, alpha) in [(5., 0.03), (3., 0.05), (1., 0.09)] {
        plate(
            renderer,
            item,
            rect.inflate(grow, grow).translate(LogicalVector::new(0., 1.5)),
            Color::from_argb_f32(alpha, 0., 0., 0.),
            LogicalBorderRadius::new_uniform(radius + grow),
        );
    }
}

impl TouchText {
    /// A single finger is on a text field.
    pub(crate) fn finger_down(
        &self,
        adapter: &Rc<dyn WindowAdapter>,
        input: &ItemRc,
        at: LogicalPoint,
    ) {
        ON_TEXT.set(true);
        if BY_FINGER.get() {
            let adapter = Rc::downgrade(adapter);
            let rest = HOLD.saturating_sub(WAITED.get());
            self.rest.start(TimerMode::SingleShot, rest, move || {
                if let Some(adapter) = adapter.upgrade() {
                    inner(&adapter).touch_text().hold(&adapter);
                }
            });
        }
        *self.finger.borrow_mut() = Finger { input: input.downgrade(), at, drags: false, bar: false };
    }

    /// Whether the finger that came down on a field moves its cursor. Only a field that already has
    /// the cursor is dragged in, and only along the line: across it, the page is scrolled.
    pub(crate) fn finger_drags(&self, at: LogicalPoint, focused: bool) -> bool {
        let mut finger = self.finger.borrow_mut();
        let way = at - finger.at;
        if way.length() > SLOP {
            self.rest.stop();
        }
        if !finger.drags && focused && way.x.abs() > SLOP && way.x.abs() > way.y.abs() {
            finger.drags = true;
        }
        finger.drags
    }

    /// The finger is lifted from a field: whether it moved the cursor there, and whether it rested.
    pub(crate) fn finger_up(&self) -> (bool, bool) {
        let finger = self.finger.take();
        self.rest.stop();
        ON_TEXT.set(false);
        (finger.drags, finger.bar)
    }

    /// The finger was taken by something else, such as a page that scrolls.
    pub(crate) fn finger_lost(&self) {
        self.finger.take();
        self.rest.stop();
        ON_TEXT.set(false);
    }

    /// Whether a press at `at` is for a handle or the toolbar.
    pub(crate) fn is_at(&self, adapter: &Rc<dyn WindowAdapter>, at: LogicalPoint) -> bool {
        self.grip.get().is_some()
            || self.place(adapter).is_some_and(|p| self.grip_at(adapter, &p, at).is_some())
    }

    /// The handle of the cursor, or the two of a selection.
    pub(crate) fn show(&self, adapter: &Rc<dyn WindowAdapter>, input: &ItemRc, bar: bool) {
        let Some(field) = input.downcast::<TextInput>() else { return };
        let field = field.as_pin_ref();
        let selection = field.has_selection();
        *self.shown.borrow_mut() = Some(Shown {
            input: input.downgrade(),
            selection,
            bar,
            list: false,
            text: field.text(),
        });
        self.bar_from.set(None);
        self.hide_later(adapter);
        adapter.request_redraw();
    }

    /// The handle under the cursor goes away by itself, as it covers the text.
    fn hide_later(&self, adapter: &Rc<dyn WindowAdapter>) {
        let stays = self.shown.borrow().as_ref().is_none_or(|s| s.selection || s.bar);
        if stays || self.grip.get().is_some() {
            self.hider.stop();
            return;
        }
        let adapter = Rc::downgrade(adapter);
        self.hider.start(TimerMode::SingleShot, HANDLE_STAYS, move || {
            if let Some(adapter) = adapter.upgrade() {
                inner(&adapter).touch_text().hide(&adapter);
            }
        });
    }

    pub(crate) fn hide(&self, adapter: &Rc<dyn WindowAdapter>) {
        self.hider.stop();
        self.grip.set(None);
        if self.shown.take().is_some() {
            adapter.request_redraw();
        }
    }

    /// The finger rests. Whether that was meant for the text: then it is not the right button.
    pub(crate) fn hold(&self, adapter: &Rc<dyn WindowAdapter>) -> bool {
        if self.grip.get().is_some() {
            return true;
        }
        let finger = self.finger.borrow().clone();
        let Some(input) = finger.input.upgrade() else { return false };
        let Some(field) = input.downcast::<TextInput>() else { return false };
        if finger.drags {
            return true;
        }
        let selected = field.as_pin_ref().finger_rests(finger.at, adapter, &input);
        {
            let mut finger = self.finger.borrow_mut();
            finger.bar = true;
            finger.drags = !selected;
        }
        feel("hold");
        // The toolbar waits until the finger is lifted.
        self.show(adapter, &input, false);
        true
    }

    /// Takes the touches of the handles and of the toolbar.
    pub(crate) fn event(&self, adapter: &Rc<dyn WindowAdapter>, event: &MouseEvent) -> bool {
        match event {
            MouseEvent::Pressed { position, .. } => {
                if self.shown.borrow().is_none() {
                    return false;
                }
                if !is_finger(event) {
                    self.hide(adapter);
                    return false;
                }
                let Some(placed) = self.place(adapter) else { return false };
                let grip = self.grip_at(adapter, &placed, *position);
                self.grip.set(grip);
                ON_TEXT.set(grip.is_some());
                self.hide_later(adapter);
                adapter.request_redraw();
                grip.is_some()
            }
            MouseEvent::Moved { position, .. } => match self.grip.get() {
                Some(Grip::Handle { which, to_line, from, mut raw, mut in_word, moved }) => {
                    let moved = moved || (*position - from).length() > 2.;
                    if moved
                        && let Some(now) =
                            self.drag(adapter, which, *position + to_line, raw, in_word)
                    {
                        (raw, in_word) = now;
                    }
                    // The field may have closed itself in a callback.
                    if self.grip.get().is_some() {
                        let grip = Grip::Handle { which, to_line, from, raw, in_word, moved };
                        self.grip.set(Some(grip));
                    }
                    adapter.request_redraw();
                    true
                }
                Some(Grip::Button(_)) => true,
                None => false,
            },
            MouseEvent::Released { position, .. } => {
                let Some(grip) = self.grip.take() else { return false };
                ON_TEXT.set(false);
                match grip {
                    Grip::Handle { which, moved, .. } => {
                        if let Some(shown) = self.shown.borrow_mut().as_mut() {
                            // A tap on the handle of the cursor opens and closes the toolbar.
                            shown.bar = match which {
                                Which::Cursor => !moved && !shown.bar,
                                _ => true,
                            };
                            shown.list = false;
                        }
                        self.hide_later(adapter);
                    }
                    Grip::Button(pressed) => {
                        let action = self.place(adapter).and_then(|p| {
                            let bar = p.bar?;
                            let (action, rect) = bar.buttons.get(pressed?)?;
                            rect.translate(bar.rect.origin.to_vector())
                                .contains(*position)
                                .then_some(*action)
                        });
                        if let Some(action) = action {
                            self.act(adapter, action);
                        }
                    }
                }
                adapter.request_redraw();
                true
            }
            MouseEvent::Exit => {
                if self.grip.take().is_some() {
                    ON_TEXT.set(false);
                    adapter.request_redraw();
                }
                false
            }
            _ => false,
        }
    }

    fn grip_at(
        &self,
        adapter: &Rc<dyn WindowAdapter>,
        placed: &Placed,
        at: LogicalPoint,
    ) -> Option<Grip> {
        if let Some(bar) = &placed.bar
            && bar.rect.contains(at)
        {
            let inside = at - bar.rect.origin.to_vector();
            return Some(Grip::Button(bar.buttons.iter().position(|(_, r)| r.contains(inside))));
        }
        let grow = (HANDLE_TOUCH - HANDLE) / 2.;
        let (which, hotspot) = placed
            .handles
            .iter()
            .map(|(which, p)| (*which, *p, handle_rect(*which, *p)))
            .filter(|(_, _, r)| r.inflate(grow, grow).contains(at))
            .min_by(|a, b| {
                (a.2.center() - at).length().total_cmp(&(b.2.center() - at).length())
            })
            .map(|(which, p, _)| (which, p))?;
        let to_line = hotspot - LogicalVector::new(0., placed.line / 2.) - at;
        let raw = self.offset_at(adapter, at + to_line).unwrap_or(0);
        let input = self.input()?;
        let text = input.downcast::<TextInput>()?.as_pin_ref().text();
        let in_word = within_word(&text, raw);
        Some(Grip::Handle { which, to_line, from: at, raw, in_word, moved: false })
    }

    fn input(&self) -> Option<ItemRc> {
        self.shown.borrow().as_ref()?.input.upgrade()
    }

    fn offset_at(&self, adapter: &Rc<dyn WindowAdapter>, at: LogicalPoint) -> Option<usize> {
        let input = self.input()?;
        let field = input.downcast::<TextInput>()?;
        let origin = input.map_to_window(input.geometry().origin);
        Some(field.as_pin_ref().byte_offset_for_position(at - origin.to_vector(), adapter, &input).0)
    }

    /// Moves an end of the selection, or the cursor, to the character at `at`. Out of the
    /// selection it goes by words, back into it by characters.
    fn drag(
        &self,
        adapter: &Rc<dyn WindowAdapter>,
        which: Which,
        at: LogicalPoint,
        last: usize,
        in_word: bool,
    ) -> Option<(usize, bool)> {
        let raw = self.offset_at(adapter, at)?;
        if raw == last {
            return Some((raw, in_word));
        }
        let input = self.input()?;
        let field = input.downcast::<TextInput>()?;
        let field = field.as_pin_ref();
        let (start, end) = field.selection_anchor_and_cursor();
        let text = field.text();
        let outwards = match which {
            Which::Cursor => false,
            Which::Start => raw < last,
            Which::End => raw > last,
        };
        let by_words = outwards && !in_word;
        let (anchor, cursor) = match which {
            Which::Cursor => (raw, raw),
            Which::Start => {
                let to = if by_words { word_around(&text, raw).0.min(start) } else { raw };
                // One character always stays selected.
                (end, to.min(before(&text, end)))
            }
            Which::End => {
                let to = if by_words { word_around(&text, raw).1.max(end) } else { raw };
                (start, to.max(after(&text, start)))
            }
        };
        let in_word = !by_words && within_word(&text, raw);
        if (anchor, cursor) != (field.anchor_position(&text), field.cursor_position(&text)) {
            field.set_selection_offsets(adapter, &input, anchor as i32, cursor as i32);
            feel("point");
        }
        Some((raw, in_word))
    }

    fn act(&self, adapter: &Rc<dyn WindowAdapter>, action: Action) {
        let Some(input) = self.input() else { return };
        let Some(field) = input.downcast::<TextInput>() else { return };
        let field = field.as_pin_ref();
        feel("tap");
        match action {
            Action::Cut => {
                self.hide(adapter);
                field.cut(adapter, &input);
            }
            Action::Copy => {
                self.hide(adapter);
                field.copy(adapter);
                // As in Android, nothing stays selected.
                let end = field.selection_anchor_and_cursor().1 as i32;
                field.set_selection_offsets(adapter, &input, end, end);
            }
            Action::Paste => {
                self.hide(adapter);
                field.paste(adapter, &input);
            }
            Action::SelectAll => {
                field.select_all(adapter, &input);
                self.show(adapter, &input, true);
            }
            Action::More | Action::Back => {
                let from = self.placed.borrow().as_ref().and_then(|p| p.bar.as_ref().map(|b| b.rect));
                self.bar_from.set(from.map(|r| (r, now(inner(adapter)))));
                if let Some(shown) = self.shown.borrow_mut().as_mut() {
                    shown.list = action == Action::More;
                }
            }
        }
    }

    /// Where everything stands in the window now.
    fn place(&self, adapter: &Rc<dyn WindowAdapter>) -> Option<Placed> {
        let (input, selection, bar, list) = {
            let shown = self.shown.borrow();
            let shown = shown.as_ref()?;
            (shown.input.upgrade()?, shown.selection, shown.bar, shown.list)
        };
        let field = input.downcast::<TextInput>()?;
        let field = field.as_pin_ref();
        let origin = input.map_to_window(input.geometry().origin).to_vector();
        let clip = input.absolute_clip_rect_and_geometry().0;
        let size = window_size(adapter.window());
        let seen = clip.inflate(2., 2.).intersection(&LogicalRect::from_size(size))?;
        let (start, end) = field.selection_anchor_and_cursor();
        let line = |offset, affinity| {
            field.cursor_rect_for_byte_offset(offset, affinity, adapter, &input).translate(origin)
        };
        let ends = if selection {
            Vec::from([
                (Which::Start, line(start, TextCursorAffinity::NextCharacter)),
                (Which::End, line(end, TextCursorAffinity::PreviousCharacter)),
            ])
        } else {
            Vec::from([(Which::Cursor, line(end, field.cursor_position_affinity()))])
        };
        let height = ends[0].1.height();
        let handles: Vec<_> = ends
            .iter()
            .filter(|(_, r)| seen.contains(r.center()))
            .map(|(which, r)| (*which, LogicalPoint::new(r.center().x, r.max_y())))
            .collect();

        let grip = self.grip.get();
        let held = match grip {
            Some(Grip::Handle { which, moved, .. }) => moved.then_some(which),
            _ => self.finger.borrow().drags.then_some(Which::Cursor),
        };
        let lens = held
            .filter(|_| adapter.renderer().supports_transformations())
            .and_then(|which| ends.iter().find(|(w, _)| *w == which))
            .filter(|(_, r)| seen.contains(r.center()))
            .map(|(_, r)| {
                let of = r.center();
                let x = of.x.clamp(LENS.0 / 2., (size.width - LENS.0 / 2.).max(LENS.0 / 2.));
                let y = (of.y - LENS_ABOVE - LENS.1 / 4.).max(LENS.1 / 2.);
                (of, LogicalPoint::new(x, y))
            });

        let around = ends
            .iter()
            .map(|(_, r)| *r)
            .reduce(|a, b| a.union(&b))
            .and_then(|r| r.inflate(0.5, 0.).intersection(&seen));
        let bar = around.filter(|_| bar && held.is_none()).and_then(|around| {
            self.place_bar(adapter, &input, field, around, size, selection, list)
        });

        let ink = field.color().color().to_argb_f32();
        let accent = field.selection_background_color().to_argb_f32();
        Some(Placed {
            handles,
            line: height,
            bar,
            lens,
            accent: Color::from_argb_f32(1., accent.red, accent.green, accent.blue),
            dark: 0.3 * ink.red + 0.59 * ink.green + 0.11 * ink.blue > 0.5,
            pressed: match grip {
                Some(Grip::Button(b)) => b,
                _ => None,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn place_bar(
        &self,
        adapter: &Rc<dyn WindowAdapter>,
        input: &ItemRc,
        field: Pin<&TextInput>,
        around: LogicalRect,
        window: LogicalSize,
        selection: bool,
        list: bool,
    ) -> Option<Bar> {
        let mut actions = Vec::new();
        if selection && !field.is_password() {
            if !field.read_only() {
                actions.push(Action::Cut);
            }
            actions.push(Action::Copy);
        }
        let clipboard = || {
            let platform = inner(adapter).context().platform();
            platform.clipboard_text(crate::platform::Clipboard::DefaultClipboard)
        };
        if !field.read_only() && clipboard().is_some_and(|t| !t.is_empty()) {
            actions.push(Action::Paste);
        }
        let length = field.text().len();
        if length > 0 && field.selection_anchor_and_cursor() != (0, length) {
            actions.push(Action::SelectAll);
        }
        if actions.is_empty() {
            return None;
        }
        let widths: Vec<(Action, Coord)> = actions
            .into_iter()
            .map(|a| {
                let label = Label {
                    text: label_of(a),
                    color: Brush::default(),
                    owner: input.clone(),
                    align: TextHorizontalAlignment::Center,
                };
                let key = label.key(a);
                let label = core::pin::pin!(label);
                let text =
                    adapter.renderer().text_size(label.as_ref(), &key, None, TextWrap::default());
                (a, (text.width.ceil() + 2. * BUTTON_PADDING).max(BUTTON_MIN))
            })
            .collect();
        let room = (window.width - 2. * MARGIN_X).max(BUTTON_MIN);
        let all: Coord = widths.iter().map(|(_, w)| w).sum();
        let mut fits = widths.len();
        if all > room {
            let mut used = BAR;
            fits = widths
                .iter()
                .take_while(|(_, w)| {
                    used += w;
                    used <= room
                })
                .count();
        }
        let list = list && fits < widths.len();
        // The toolbar without its list: the list grows out of its right end.
        let mut flat: Vec<(Action, Coord)> = widths[..fits].to_vec();
        if fits < widths.len() {
            flat.push((Action::More, BAR));
        }
        let width: Coord = flat.iter().map(|(_, w)| w).sum();
        let left = (around.center().x - width / 2.)
            .min(window.width - MARGIN_X - width)
            .max(MARGIN_X.min((window.width - width) / 2.).max(0.));
        let over = around.min_y() - MARGIN_Y - BAR;
        let below = around.max_y() + HANDLE + MARGIN_Y;
        let up = over >= 0.;
        let top = if up {
            over
        } else if below + BAR <= window.height {
            below
        } else {
            (window.height - BAR).clamp(0., MARGIN_Y)
        };
        if !list {
            let mut x = 0.;
            let buttons = flat
                .into_iter()
                .map(|(a, w)| {
                    let r = LogicalRect::new(LogicalPoint::new(x, 0.), LogicalSize::new(w, BAR));
                    x += w;
                    (a, r)
                })
                .collect();
            let rect = LogicalRect::new(LogicalPoint::new(left, top), LogicalSize::new(width, BAR));
            return Some(Bar { rect, buttons, list });
        }
        let rows = &widths[fits..];
        let wide = rows.iter().map(|(_, w)| *w).fold(2. * BAR, Coord::max);
        let high = BAR * (rows.len() + 1) as Coord;
        // Upwards from the toolbar where there is room for it, and downwards otherwise.
        let upwards = up && top + BAR - high >= 0.;
        let row = |i: usize| {
            LogicalRect::new(LogicalPoint::new(0., BAR * i as Coord), LogicalSize::new(wide, BAR))
        };
        let shift = usize::from(!upwards);
        let mut buttons: Vec<_> =
            rows.iter().enumerate().map(|(i, (a, _))| (*a, row(i + shift))).collect();
        buttons.push((Action::Back, row(if upwards { rows.len() } else { 0 })));
        let y = if upwards { top + BAR - high } else { top.min(window.height - high).max(0.) };
        let rect = LogicalRect::new(
            LogicalPoint::new((left + width - wide).max(0.), y),
            LogicalSize::new(wide, high),
        );
        Some(Bar { rect, buttons, list })
    }

    /// Before a frame: follows the text wherever it went and tells what must be drawn anew.
    pub(crate) fn prepare(&self, adapter: &Rc<dyn WindowAdapter>) {
        if self.shown.borrow().is_none()
            && self.placed.borrow().is_none()
            && self.leaving.borrow().is_none()
        {
            return;
        }
        let stale = self.shown.borrow().as_ref().is_some_and(|shown| {
            let Some(input) = shown.input.upgrade() else { return true };
            let Some(field) = input.downcast::<TextInput>() else { return true };
            let field = field.as_pin_ref();
            // Typing, or the selection taken away by the program.
            !field.has_focus()
                || !field.enabled()
                || field.text() != shown.text
                || field.has_selection() != shown.selection
        });
        if stale {
            self.hider.stop();
            self.grip.set(None);
            self.shown.take();
        }
        let now = now(inner(adapter));
        let new = self.place(adapter);
        let old = self.placed.replace(new.clone());
        let had_bar = old.as_ref().is_some_and(|p| p.bar.is_some());
        let has_bar = new.as_ref().is_some_and(|p| p.bar.is_some());
        if has_bar != had_bar {
            self.bar_since.set(has_bar.then_some(now));
            self.bar_from.set(None);
        }
        if let Some(old) = &old {
            // What is no longer there fades out where it was.
            let gone = Placed {
                handles: if new.is_none() { old.handles.clone() } else { Vec::new() },
                bar: if has_bar { None } else { old.bar.clone() },
                lens: None,
                ..old.clone()
            };
            if !gone.handles.is_empty() || gone.bar.is_some() {
                *self.leaving.borrow_mut() = Some((gone, now));
            }
        }
        let leaving = self.leaving.borrow().as_ref().and_then(|(p, _)| p.bounds());
        let from = self.bar_from.get().map(|(r, _)| r.inflate(8., 8.));
        if old != new || leaving.is_some() || self.moves(now) {
            let rects = [
                old.as_ref().and_then(Placed::bounds),
                new.as_ref().and_then(Placed::bounds),
                leaving,
                from,
            ];
            for rect in rects.into_iter().flatten() {
                adapter.renderer().mark_dirty_region(rect.into());
            }
        }
        if self.leaving.borrow().as_ref().is_some_and(|(_, t)| progress(*t, now, FADE) >= 1.) {
            self.leaving.take();
        }
    }

    fn moves(&self, now: Duration) -> bool {
        self.leaving.borrow().is_some()
            || self.bar_since.get().is_some_and(|t| progress(t, now, FADE) < 1.)
            || self.bar_from.get().is_some_and(|(_, t)| progress(t, now, RESIZE) < 1.)
    }

    /// Over everything else in the window.
    pub(crate) fn render(&self, window: &WindowInner, renderer: &mut dyn ItemRenderer) {
        if self.placed.borrow().is_none() && self.leaving.borrow().is_none() {
            return;
        }
        let Some(root) = window.try_component().map(ItemRc::new_root) else { return };
        let turns = window.window_adapter().renderer().supports_transformations();
        let now = now(window);
        if let Some((placed, since)) = &*self.leaving.borrow() {
            renderer.save_state();
            renderer.apply_opacity(1. - progress(*since, now, FADE));
            for (which, at) in &placed.handles {
                draw_handle(renderer, &root, *which, *at, placed.accent, turns);
            }
            if let Some(bar) = &placed.bar {
                draw_bar(renderer, &root, placed, bar, bar.rect, 1.);
            }
            renderer.restore_state();
        }
        if let Some(placed) = &*self.placed.borrow() {
            for (which, at) in &placed.handles {
                draw_handle(renderer, &root, *which, *at, placed.accent, turns);
            }
            if let (Some((of, at)), Some(input)) = (placed.lens, self.input()) {
                draw_lens(renderer, &root, &input, of, at, placed);
            }
            if let Some(bar) = &placed.bar {
                let appears = self.bar_since.get().map_or(1., |t| progress(t, now, FADE));
                let (rect, grown) = match self.bar_from.get() {
                    Some((from, since)) => {
                        let k = progress(since, now, RESIZE);
                        let between = |a: Coord, b: Coord| a + (b - a) * k;
                        let rect = LogicalRect::new(
                            LogicalPoint::new(
                                between(from.min_x(), bar.rect.min_x()),
                                between(from.min_y(), bar.rect.min_y()),
                            ),
                            LogicalSize::new(
                                between(from.width(), bar.rect.width()),
                                between(from.height(), bar.rect.height()),
                            ),
                        );
                        (rect, k)
                    }
                    None => (bar.rect, 1.),
                };
                renderer.save_state();
                renderer.apply_opacity(appears);
                draw_bar(renderer, &root, placed, bar, rect, grown);
                renderer.restore_state();
            }
        }
        if self.moves(now) {
            crate::animations::CURRENT_ANIMATION_DRIVER.with(|d| d.set_has_active_animations());
        }
    }
}

fn draw_handle(
    renderer: &mut dyn ItemRenderer,
    item: &ItemRc,
    which: Which,
    at: LogicalPoint,
    color: Color,
    turns: bool,
) {
    let r = HANDLE / 2.;
    match which {
        Which::Start => {
            plate(renderer, item, handle_rect(which, at), color, LogicalBorderRadius::new(r, 0., r, r))
        }
        Which::End => {
            plate(renderer, item, handle_rect(which, at), color, LogicalBorderRadius::new(0., r, r, r))
        }
        Which::Cursor if turns => {
            // The same drop with its corner up.
            renderer.save_state();
            renderer.translate(at.to_vector());
            renderer.rotate(45.);
            let rect = LogicalRect::from_size(LogicalSize::new(HANDLE, HANDLE));
            plate(renderer, item, rect, color, LogicalBorderRadius::new(0., r, r, r));
            renderer.restore_state();
        }
        Which::Cursor => plate(
            renderer,
            item,
            handle_rect(which, at),
            color,
            LogicalBorderRadius::new_uniform(r),
        ),
    }
}

fn colors(placed: &Placed) -> (Color, Color) {
    // `materialColorSurfaceContainerHighest`, `materialColorOnSurface`
    if placed.dark {
        (Color::from_rgb_u8(0x34, 0x35, 0x3b), Color::from_rgb_u8(0xe4, 0xe2, 0xe9))
    } else {
        (Color::from_rgb_u8(0xf3, 0xf3, 0xf8), Color::from_rgb_u8(0x1b, 0x1b, 0x20))
    }
}

/// `rect` is where the plate is on its way to `bar.rect`, `grown` how far it is.
fn draw_bar(
    renderer: &mut dyn ItemRenderer,
    item: &ItemRc,
    placed: &Placed,
    bar: &Bar,
    rect: LogicalRect,
    grown: f32,
) {
    let (back, ink) = colors(placed);
    shadow(renderer, item, rect, RADIUS);
    plate(renderer, item, rect, back, LogicalBorderRadius::new_uniform(RADIUS));
    renderer.save_state();
    if grown < 1. {
        renderer.combine_clip(rect, LogicalBorderRadius::default());
        renderer.apply_opacity(grown);
    }
    for (i, (action, button)) in bar.buttons.iter().enumerate() {
        let button = button.translate(bar.rect.origin.to_vector());
        if placed.pressed == Some(i) {
            plate(
                renderer,
                item,
                button.inflate(-4., -4.),
                ink.with_alpha(0.12),
                LogicalBorderRadius::new_uniform(RADIUS - 4.),
            );
        }
        let dot = |renderer: &mut dyn ItemRenderer, x: Coord, y: Coord, w: Coord, h: Coord| {
            let rect = LogicalRect::new(
                button.center() + LogicalVector::new(x - w / 2., y - h / 2.),
                LogicalSize::new(w, h),
            );
            plate(renderer, item, rect, ink, LogicalBorderRadius::new_uniform(w.min(h) / 2.));
        };
        match action {
            Action::More => {
                for y in [-6., 0., 6.] {
                    dot(renderer, 0., y, 4., 4.);
                }
            }
            Action::Back => {
                // An arrow to the left, of short steps: not every renderer turns things.
                dot(renderer, 0., 0., 16., 2.);
                for step in 1..=12 {
                    let d = step as Coord * 0.5;
                    dot(renderer, -7. + d, -d, 2., 2.);
                    dot(renderer, -7. + d, d, 2., 2.);
                }
            }
            action => {
                let align = if bar.list {
                    TextHorizontalAlignment::Left
                } else {
                    TextHorizontalAlignment::Center
                };
                let label = Label {
                    text: label_of(*action),
                    color: ink.into(),
                    owner: item.clone(),
                    align,
                };
                let key = label.key(*action);
                let label = core::pin::pin!(label);
                let inset = if bar.list { BUTTON_PADDING } else { 0. };
                renderer.save_state();
                renderer.translate(button.origin.to_vector() + LogicalVector::new(inset, 0.));
                renderer.draw_text(
                    label.as_ref(),
                    &key,
                    LogicalSize::new(button.width() - inset, button.height()),
                    &CachedRenderingData::default(),
                );
                renderer.restore_state();
            }
        }
    }
    renderer.restore_state();
}

/// The line under the finger, larger, over the finger.
fn draw_lens(
    renderer: &mut dyn ItemRenderer,
    item: &ItemRc,
    input: &ItemRc,
    of: LogicalPoint,
    at: LogicalPoint,
    placed: &Placed,
) {
    let Some(field) = input.downcast::<TextInput>() else { return };
    let rect = lens_rect(at);
    let radius = LENS.1 / 2.;
    shadow(renderer, item, rect, radius);
    plate(renderer, item, rect, colors(placed).0, LogicalBorderRadius::new_uniform(radius));
    let geometry = input.geometry();
    let origin = input.map_to_window(geometry.origin);
    renderer.save_state();
    // The renderers cut along straight lines only: the text stays off the round ends.
    if renderer.combine_clip(rect.inflate(-8., -2.), LogicalBorderRadius::default()) {
        renderer.translate(at.to_vector());
        renderer.scale(ZOOM, ZOOM);
        renderer.translate(origin - of);
        renderer.draw_text_input(field.as_pin_ref(), input, geometry.size);
    }
    renderer.restore_state();
}

fn window_size(window: &Window) -> LogicalSize {
    crate::lengths::logical_size_from_api(window.size().to_logical(window.scale_factor()))
}

fn before(text: &str, offset: usize) -> usize {
    text[..offset].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn after(text: &str, offset: usize) -> usize {
    text[offset..].chars().next().map_or(offset, |c| offset + c.len_utf8())
}

/// The word `offset` is in; between words, `offset` itself.
fn word_around(text: &str, offset: usize) -> (usize, usize) {
    use unicode_segmentation::UnicodeSegmentation;
    text.unicode_word_indices()
        .map(|(start, word)| (start, start + word.len()))
        .find(|(start, end)| (*start..=*end).contains(&offset))
        .unwrap_or((offset, offset))
}

fn within_word(text: &str, offset: usize) -> bool {
    let (start, end) = word_around(text, offset);
    start < offset && offset < end
}
