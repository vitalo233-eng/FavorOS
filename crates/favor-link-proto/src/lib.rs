//! Favor Link connects a person's own devices. It is a service of FavorOS and not part of this repository.
//! This stand-in has the one type the compositor needs; no event ever arrives through it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEventPayload {
    PointerMoveRel {
        dx: i16,
        dy: i16,
    },
    PointerMoveAbs {
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    },
    PointerButton {
        button: u16,
        pressed: bool,
    },
    PointerScroll {
        dx: i16,
        dy: i16,
    },
    Key {
        code: u32,
        pressed: bool,
        is_keysym: bool,
    },
    Touch {
        slot: u8,
        /// 0 = down, 1 = move, 2 = up, 3 = cancel
        phase: u8,
        x: u16,
        y: u16,
    },
    Stylus {
        x: u16,
        y: u16,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
    },
    ReleaseAll,
}

impl InputEventPayload {
    pub fn decode(_: &[u8]) -> Result<Self, &'static str> {
        Err("Favor Link is not part of this build")
    }
}
