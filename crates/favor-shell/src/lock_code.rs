//! A PIN or a pattern on the lock screen: what is typed so far, and whose code it is.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use favor_bio::code::{self, Kind};
use slint::ComponentHandle;

use crate::ui::{LockCode as Ui, LockScreenWindow, LockWay};

const BACK: i32 = 10;
const ALL_BACK: i32 = 11;

#[derive(Default)]
pub struct LockCode {
    typed: String,
    /// The PIN is checked at so many digits.
    digits: Option<usize>,
    keys: Rc<RefCell<Vec<i32>>>,
    drawing: Rc<RefCell<Option<String>>>,
    felt: Rc<Cell<bool>>,
}

impl LockCode {
    pub fn wire(&self, ui: &LockScreenWindow) {
        let g = ui.global::<Ui>();
        let keys = self.keys.clone();
        g.on_key(move |k| keys.borrow_mut().push(k));
        let drawing = self.drawing.clone();
        g.on_drawn(move |d| *drawing.borrow_mut() = Some(d.to_string()));
        let felt = self.felt.clone();
        g.on_felt(move || felt.set(true));
    }

    /// Another person, or the same anew.
    pub fn follow(&mut self, ui: &LockScreenWindow, root: &Path, login: Option<&str>) {
        // At a distance only the password lets in.
        let code = login.filter(|_| std::env::var_os("FAVOR_REMOTE_GREETER").is_none()).and_then(|l| code::of(root, l));
        let g = ui.global::<Ui>();
        g.set_used_up(code.is_some() && login.is_some_and(|l| code::used_up(root, l)));
        g.set_kind(match code.as_ref().map(|c| c.kind) {
            None => LockWay::Password,
            Some(Kind::Pin) => LockWay::Pin,
            Some(Kind::Pattern) => LockWay::Pattern,
        });
        self.digits = code.and_then(|c| c.digits);
    }

    /// Nothing is typed, and the code is asked for first.
    pub fn start(&mut self, ui: &LockScreenWindow) {
        ui.global::<Ui>().set_by_password(false);
        self.clear(ui);
    }

    pub fn clear(&mut self, ui: &LockScreenWindow) {
        self.typed.clear();
        self.keys.borrow_mut().clear();
        *self.drawing.borrow_mut() = None;
        let g = ui.global::<Ui>();
        g.set_count(0);
        g.set_cleared(g.get_cleared().wrapping_add(1));
    }

    pub fn way(ui: &LockScreenWindow) -> LockWay {
        ui.global::<Ui>().get_way()
    }

    /// A key of a real keyboard. `false`: it is not for a PIN.
    pub fn press(&mut self, keysym: u32) -> bool {
        let k = match keysym {
            0x30..=0x39 => keysym - 0x30,
            // The digits of the block on the right.
            0xffb0..=0xffb9 => keysym - 0xffb0,
            0xff08 => BACK as u32,
            0xffff => ALL_BACK as u32,
            // Enter is what a password ends with: here it does nothing.
            0xff0d | 0xff8d => return true,
            _ => return false,
        };
        self.keys.borrow_mut().push(k as i32);
        true
    }

    /// The device answers a finger that has reached a key or a dot.
    pub fn take_felt(&self) -> bool {
        self.felt.replace(false)
    }

    /// Something is typed: an earlier mistake is forgotten.
    pub fn is_waiting(&self) -> bool {
        !self.keys.borrow().is_empty()
    }

    /// Takes in what was pressed; gives a code that is ready to be checked.
    pub fn take(&mut self, ui: &LockScreenWindow) -> Option<String> {
        if let Some(d) = self.drawing.borrow_mut().take() {
            return Some(d);
        }
        let keys = std::mem::take(&mut *self.keys.borrow_mut());
        let mut ready = false;
        for k in keys {
            match k {
                0..=9 if self.typed.len() < code::LONGEST => self.typed.push((b'0' + k as u8) as char),
                BACK => {
                    self.typed.pop();
                }
                ALL_BACK => self.typed.clear(),
                _ => {}
            }
            ready = k <= 9 && self.digits == Some(self.typed.len());
            if ready {
                break;
            }
        }
        ui.global::<Ui>().set_count(self.typed.len() as i32);
        ready.then(|| self.typed.clone())
    }
}
