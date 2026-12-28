//! Marking up a picture: arrows, frames, pen, marker, text, hiding of secrets, cropping.
//!
//! The shell takes the pictures (its own screenshot window); this program changes one.

pub mod draw;
pub mod files;
pub mod ocr;

pub use draw::{Canvas, Op, Style};

/// What was done to the picture, with undo and redo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    done: Vec<Op>,
    undone: Vec<Op>,
    /// How many operations the saved copy has; `None` when that state can no longer be reached.
    saved: Option<usize>,
}

impl History {
    pub fn new() -> Self {
        Self { saved: Some(0), ..Default::default() }
    }

    pub fn push(&mut self, op: Op) {
        if self.saved.is_some_and(|n| n > self.done.len()) {
            self.saved = None;
        }
        self.undone.clear();
        self.done.push(op);
    }

    pub fn undo(&mut self) -> bool {
        self.done.pop().map(|op| self.undone.push(op)).is_some()
    }

    pub fn redo(&mut self) -> bool {
        self.undone.pop().map(|op| self.done.push(op)).is_some()
    }

    pub fn ops(&self) -> &[Op] {
        &self.done
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    /// Everything so far is in a file. `n`: how many operations that file has.
    pub fn saved(&mut self, n: usize) {
        self.saved = Some(n);
    }

    pub fn unsaved(&self) -> bool {
        self.saved != Some(self.done.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hide(n: u64) -> Op {
        Op::Hide { rect: (0.0, 0.0, 9.0, 9.0), seed: n }
    }

    #[test]
    fn undo_redo_and_what_is_not_saved() {
        let mut h = History::new();
        assert!(!h.unsaved() && !h.undo() && !h.redo());
        h.push(hide(1));
        h.push(hide(2));
        assert!(h.unsaved());
        h.saved(2);
        assert!(!h.unsaved());
        assert!(h.undo() && h.unsaved());
        assert!(h.redo() && !h.unsaved());
        // Another way from the middle: the saved state is gone.
        h.undo();
        h.push(hide(3));
        assert!(h.unsaved() && !h.can_redo());
        assert_eq!(h.ops(), [hide(1), hide(3)]);
    }
}
