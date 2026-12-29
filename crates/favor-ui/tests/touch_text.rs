//! Text under a finger behaves as in Android: see `third_party/i-slint-core/touch_text.rs`.
//! With `FAVOR_SHOTS=dir` it also draws what it sees.

use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Clipboard, Platform, WindowAdapter, WindowEvent};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

slint::slint! {
    export component Page inherits Window {
        width: 360px;
        height: 400px;
        background: #f4f4f8;
        in-out property <string> text <=> field.text;
        in property <bool> secret;
        out property <int> scrolled: -flick.viewport-y / 1px;
        out property <bool> focused: field.has-focus;
        flick := Flickable {
            viewport-height: 900px;
            field := TextInput {
                x: 20px;
                y: 150px;
                width: 320px;
                height: 40px;
                font-size: 16px;
                color: #1b1b20;
                selection-background-color: #3366cc;
                vertical-alignment: center;
                single-line: true;
                input-type: root.secret ? InputType.password : InputType.text;
            }
        }
        public function selected() -> string { field.copy(); return ""; }
    }
}

thread_local! {
    static TIME: Cell<u64> = const { Cell::new(0) };
    static CLIP: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Desk(Rc<MinimalSoftwareWindow>);

impl Platform for Desk {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(TIME.get())
    }
    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if matches!(clipboard, Clipboard::DefaultClipboard) {
            CLIP.set(text.into());
        }
    }
    fn clipboard_text(&self, _: Clipboard) -> Option<String> {
        Some(CLIP.with_borrow(Clone::clone))
    }
}

struct Hand {
    window: Rc<MinimalSoftwareWindow>,
    page: Page,
    shots: Cell<u32>,
}

impl Hand {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Desk(window.clone()))).unwrap();
        CLIP.set(String::new());
        let page = Page::new().unwrap();
        window.set_size(slint::PhysicalSize::new(360, 400));
        page.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let hand = Self { window, page, shots: Cell::new(0) };
        hand.wait(20);
        hand
    }

    fn wait(&self, ms: u64) {
        for _ in 0..ms.div_ceil(10) {
            TIME.set(TIME.get() + 10);
            slint::platform::update_timers_and_animations();
        }
        self.look("");
    }

    fn look(&self, name: &str) -> Vec<PremultipliedRgbaColor> {
        let mut buf = vec![PremultipliedRgbaColor::default(); 360 * 400];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, 360);
        });
        if let (Some(dir), false) = (std::env::var_os("FAVOR_SHOTS"), name.is_empty()) {
            let mut img = image::RgbaImage::new(360, 400);
            for (px, c) in img.pixels_mut().zip(&buf) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            let n = self.shots.replace(self.shots.get() + 1);
            img.save(std::path::Path::new(&dir).join(format!("{name}-{n}.png"))).unwrap();
        }
        buf
    }

    fn touch(&self, x: f32, y: f32, phase: TouchPhase) {
        let event = InternalEvent::Touch { id: 1, position: LogicalPoint::new(x, y), phase, event_time: None, history: Default::default() };
        self.window.dispatch_event(WindowEvent::internal(event));
        self.wait(10);
    }

    fn tap(&self, x: f32, y: f32) {
        self.touch(x, y, TouchPhase::Started);
        self.wait(30);
        self.touch(x, y, TouchPhase::Ended);
        self.wait(200);
    }

    /// Whether the text took the rest.
    fn hold(&self, x: f32, y: f32) -> bool {
        self.touch(x, y, TouchPhase::Started);
        self.wait(400);
        WindowInner::from_pub(self.window.window()).text_hold()
    }

    fn drag(&self, from: (f32, f32), to: (f32, f32)) {
        self.touch(from.0, from.1, TouchPhase::Started);
        self.wait(120);
        for i in 1..=10 {
            let k = i as f32 / 10.0;
            self.touch(from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k, TouchPhase::Moved);
        }
        self.look("dragged");
        self.touch(to.0, to.1, TouchPhase::Ended);
        self.wait(200);
    }

    fn selected(&self) -> String {
        CLIP.set(String::new());
        self.page.invoke_selected();
        CLIP.with_borrow(Clone::clone)
    }

    /// The first pixel of this colour under the text, from the left.
    fn handles(&self) -> Vec<(f32, f32)> {
        let buf = self.look("");
        let blue = |x: usize, y: usize| {
            let c = buf[y * 360 + x];
            (c.red, c.green, c.blue) == (0x33, 0x66, 0xcc)
        };
        let row = 192;
        let mut found = Vec::new();
        let mut x = 0;
        while x < 360 {
            if blue(x, row) {
                let from = x;
                while x < 360 && blue(x, row) {
                    x += 1;
                }
                found.push(((from + x) as f32 / 2.0, row as f32));
            }
            x += 1;
        }
        found
    }
}

#[test]
fn a_tap_puts_the_cursor_and_a_handle_that_goes_away() {
    let h = Hand::new();
    h.page.set_text("hello brave world".into());
    h.touch(60.0, 170.0, TouchPhase::Started);
    h.wait(150);
    assert!(!h.page.get_focused(), "the keyboard waits until the finger is lifted");
    h.touch(60.0, 170.0, TouchPhase::Ended);
    h.wait(100);
    assert!(h.page.get_focused());
    assert_eq!(h.selected(), "");
    h.look("tap");
    assert_eq!(h.handles().len(), 1);
    h.wait(4300);
    h.wait(300);
    assert_eq!(h.handles().len(), 0);
}

#[test]
fn a_page_is_scrolled_from_a_field_and_the_field_stays_as_it_was() {
    let h = Hand::new();
    h.page.set_text("hello brave world".into());
    h.touch(60.0, 170.0, TouchPhase::Started);
    for i in 1..=10 {
        h.touch(60.0, 170.0 - 8.0 * i as f32, TouchPhase::Moved);
    }
    h.touch(60.0, 90.0, TouchPhase::Ended);
    h.wait(100);
    assert!(h.page.get_scrolled() > 30, "{}", h.page.get_scrolled());
    assert!(!h.page.get_focused());
}

#[test]
fn a_finger_along_the_line_moves_the_cursor_and_selects_nothing() {
    let h = Hand::new();
    h.page.set_text("hello brave world".into());
    h.tap(30.0, 170.0);
    let before = h.handles()[0].0;
    h.drag((60.0, 170.0), (120.0, 172.0));
    assert_eq!(h.selected(), "");
    let after = h.handles()[0].0;
    assert!(after > before + 60.0, "{before} {after}");
    assert_eq!(h.page.get_scrolled(), 0);
}

#[test]
fn words_of_other_alphabets_are_words() {
    let h = Hand::new();
    h.page.set_text("раз, два три".into());
    assert!(h.hold(70.0, 170.0));
    assert_eq!(h.selected(), "два");
    h.touch(70.0, 170.0, TouchPhase::Ended);
    h.wait(200);
    let ends = h.handles();
    h.drag((ends[0].0, 200.0), (ends[0].0 - 20.0, 200.0));
    assert_eq!(h.selected(), "раз, два");
}

#[test]
fn a_resting_finger_selects_a_word_and_the_handles_change_it() {
    let h = Hand::new();
    h.page.set_text("hello brave world".into());
    assert!(h.hold(80.0, 170.0));
    assert_eq!(h.selected(), "brave");
    h.touch(80.0, 170.0, TouchPhase::Ended);
    h.wait(200);
    h.look("word");
    let ends = h.handles();
    assert_eq!(ends.len(), 2, "{ends:?}");
    // Outwards by words.
    h.drag((ends[1].0, 200.0), (ends[1].0 + 20.0, 200.0));
    assert_eq!(h.selected(), "brave world");
    // Back into a word by letters, and out again by letters too.
    let ends = h.handles();
    h.drag((ends[1].0, 200.0), (ends[1].0 - 20.0, 200.0));
    let shorter = h.selected();
    assert!("brave world".starts_with(&shorter) && shorter.len() > 6 && shorter.len() < 11, "{shorter}");
    // An end never passes the other one.
    let ends = h.handles();
    h.drag((ends[0].0, 200.0), (350.0, 200.0));
    assert_eq!(h.selected(), shorter[shorter.len() - 1..]);
}

#[test]
fn the_toolbar_copies_cuts_and_pastes() {
    let h = Hand::new();
    h.page.set_text("hello brave world".into());
    CLIP.set("x".into());
    assert!(h.hold(80.0, 170.0));
    h.touch(80.0, 170.0, TouchPhase::Ended);
    h.wait(300);
    // Cut is the first button, over the word.
    let x = (16..200).find(|x| button_ink(&h, *x)).expect("a toolbar over the text") as f32 + 6.0;
    h.tap(x, 126.0);
    assert_eq!(h.page.get_text(), "hello  world");
    assert_eq!(CLIP.with_borrow(Clone::clone), "brave");
    h.wait(300);
    h.look("cut");
    // Where no word is, the finger that rests offers to paste.
    h.page.set_text("".into());
    assert!(h.hold(60.0, 170.0));
    h.touch(60.0, 170.0, TouchPhase::Ended);
    h.wait(300);
    h.look("empty");
    h.tap(40.0, 126.0);
    assert_eq!(h.page.get_text(), "brave");
}

/// Dark letters of the toolbar in this column.
fn button_ink(h: &Hand, x: usize) -> bool {
    let buf = h.look("");
    (112..140).any(|y| buf[y * 360 + x].red < 0x60)
}

#[test]
fn a_password_is_not_copied() {
    let h = Hand::new();
    h.page.set_secret(true);
    h.page.set_text("secret".into());
    assert!(h.hold(40.0, 170.0));
    h.touch(40.0, 170.0, TouchPhase::Ended);
    h.wait(300);
    h.look("password");
    assert_eq!(CLIP.with_borrow(Clone::clone), "");
}

#[test]
fn a_finger_elsewhere_is_not_for_the_text() {
    let h = Hand::new();
    h.page.set_text("hello".into());
    assert!(!h.hold(60.0, 300.0));
    h.touch(60.0, 300.0, TouchPhase::Ended);
}
