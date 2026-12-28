//! A finger in our programs.

use std::rc::Rc;

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Platform, WindowAdapter, WindowEvent,
    },
    ComponentHandle,
};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The way a touch reaches our programs (`third_party/i-slint-backend-winit`).
#[path = "../../../third_party/i-slint-backend-winit/touch_hold.rs"]
mod touch_hold;

slint::slint! {
    export component Hands inherits Window {
        width: 400px;
        height: 300px;
        in-out property <string> log;
        out property <bool> down: ta.pressed || ta.has-hover;
        ta := TouchArea {
            pointer-event(e) => {
                if e.kind == PointerEventKind.up && e.button == PointerEventButton.left { root.log += "up "; }
                if e.kind == PointerEventKind.up && e.button == PointerEventButton.right { root.log += "menu@" + self.mouse-x / 1px + " "; }
                if e.kind == PointerEventKind.cancel { root.log += "cancel "; }
            }
            clicked => { root.log += "click "; }
            moved => { root.log += "moved "; }
        }
    }
}

#[test]
fn a_finger_that_rests_is_the_right_button() {
    use i_slint_core::input::TouchPhase::{Cancelled, Ended, Moved, Started};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
    let ui = Hands::new().unwrap();
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(400, 300));
    let hold = std::cell::RefCell::new(touch_hold::TouchHold::default());
    let send = |events: Vec<i_slint_core::platform::InternalEvent>| {
        for e in events {
            window.dispatch_event(WindowEvent::internal(e));
        }
    };
    let touch = |id, x: f32, phase| {
        let events = hold.borrow_mut().touch(id, i_slint_core::lengths::LogicalPoint::new(x, 50.0), phase);
        send(events);
    };
    let held = || {
        let events = hold.borrow_mut().held();
        send(events);
    };
    let said = |want: &str| {
        assert_eq!(ui.get_log().trim(), want);
        ui.set_log("".into());
    };
    // A tap.
    touch(1, 40.0, Started);
    assert!(hold.borrow().rests());
    touch(1, 41.0, Ended);
    said("click up");
    // It rests: the menu, and nothing is clicked when it leaves.
    touch(1, 40.0, Started);
    touch(1, 44.0, Moved);
    assert!(hold.borrow().rests());
    ui.set_log("".into());
    held();
    touch(1, 47.0, Moved);
    touch(1, 47.0, Ended);
    said("cancel menu@40");
    assert!(!ui.get_down());
    // It goes on after that: the left button from where it is.
    touch(1, 40.0, Started);
    held();
    ui.set_log("".into());
    touch(1, 90.0, Moved);
    assert!(ui.get_down());
    touch(1, 95.0, Moved);
    touch(1, 95.0, Ended);
    said("moved click up");
    // It moves, or there are two of them: no menu.
    touch(1, 40.0, Started);
    touch(1, 60.0, Moved);
    assert!(!hold.borrow().rests());
    touch(1, 60.0, Ended);
    touch(1, 40.0, Started);
    touch(2, 200.0, Started);
    assert!(!hold.borrow().rests());
    touch(2, 200.0, Ended);
    touch(1, 40.0, Ended);
    // The system took the touch for a gesture of its own: nothing is clicked.
    ui.set_log("".into());
    touch(1, 40.0, Started);
    touch(1, 40.0, Cancelled);
    said("cancel");
    assert!(!ui.get_down());
}
