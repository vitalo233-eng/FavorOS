//! Sticky keys (Settings → Accessibility): tapping a modifier latches it for the next key,
//! tapping it twice locks it until it is tapped again. Latched modifiers are injected as real
//! key presses right before the next key and released right after it, so clients and compositor
//! shortcuts see an ordinary chord (Ctrl, then C → Ctrl+C).

/// xkb keycodes (evdev + 8) of Ctrl, Shift, Alt, AltGr and Super.
const MODIFIERS: [u32; 8] = [29 + 8, 97 + 8, 42 + 8, 54 + 8, 56 + 8, 100 + 8, 125 + 8, 126 + 8];

pub fn is_modifier(code: u32) -> bool {
    MODIFIERS.contains(&code)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inject {
    Press(u32),
    Release(u32),
}

#[derive(Debug, Default, Clone)]
pub struct StickyKeys {
    latched: Vec<u32>,
    locked: Vec<u32>,
    /// Modifier pressed with nothing else yet (a tap if released next).
    tap: Option<u32>,
    /// Real key the injected modifiers belong to, and the modifiers injected for it.
    held: Option<(u32, Vec<u32>)>,
}

impl StickyKeys {
    /// Modifiers waiting for the next key (latched or locked), for the panel indicator.
    pub fn active(&self) -> impl Iterator<Item = u32> + '_ {
        self.latched.iter().chain(self.locked.iter()).copied()
    }

    pub fn is_idle(&self) -> bool {
        self.latched.is_empty() && self.locked.is_empty() && self.held.is_none()
    }

    pub fn reset(&mut self) -> Vec<Inject> {
        let out = self.held.take().map(|(_, m)| m.into_iter().map(Inject::Release).collect()).unwrap_or_default();
        *self = Self::default();
        out
    }

    /// Before the real event is handled: presses to inject first.
    pub fn before(&mut self, code: u32, pressed: bool) -> Vec<Inject> {
        if is_modifier(code) {
            if pressed {
                self.tap = Some(code);
            }
            return Vec::new();
        }
        if !pressed {
            return Vec::new();
        }
        self.tap = None;
        if self.held.is_some() {
            return Vec::new(); // a second key while the first is still down: keep the chord
        }
        let mods: Vec<u32> = self.active().collect();
        if mods.is_empty() {
            return Vec::new();
        }
        self.held = Some((code, mods.clone()));
        mods.into_iter().map(Inject::Press).collect()
    }

    /// After the real event is handled: releases to inject, latch/lock bookkeeping.
    pub fn after(&mut self, code: u32, pressed: bool) -> Vec<Inject> {
        if is_modifier(code) {
            if !pressed && self.tap == Some(code) {
                self.tap = None;
                if let Some(i) = self.locked.iter().position(|c| *c == code) {
                    self.locked.remove(i);
                } else if let Some(i) = self.latched.iter().position(|c| *c == code) {
                    self.latched.remove(i);
                    self.locked.push(code);
                } else {
                    self.latched.push(code);
                }
            }
            return Vec::new();
        }
        if pressed {
            return Vec::new();
        }
        match self.held.take() {
            Some((k, mods)) if k == code => {
                self.latched.clear();
                mods.into_iter().map(Inject::Release).collect()
            }
            other => {
                self.held = other;
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CTRL: u32 = 37;
    const SHIFT: u32 = 50;
    const C: u32 = 54;
    const V: u32 = 55;

    fn tap(s: &mut StickyKeys, k: u32) {
        assert!(s.before(k, true).is_empty());
        assert!(s.after(k, true).is_empty());
        assert!(s.before(k, false).is_empty());
        assert!(s.after(k, false).is_empty());
    }

    #[test]
    fn latch_applies_once() {
        let mut s = StickyKeys::default();
        tap(&mut s, CTRL);
        assert_eq!(s.before(C, true), vec![Inject::Press(CTRL)]);
        assert!(s.after(C, true).is_empty());
        assert!(s.before(C, false).is_empty());
        assert_eq!(s.after(C, false), vec![Inject::Release(CTRL)]);
        // Next key is plain.
        assert!(s.before(V, true).is_empty());
        assert!(s.is_idle());
    }

    #[test]
    fn double_tap_locks_until_tapped_again() {
        let mut s = StickyKeys::default();
        tap(&mut s, SHIFT);
        tap(&mut s, SHIFT);
        for k in [C, V] {
            assert_eq!(s.before(k, true), vec![Inject::Press(SHIFT)]);
            assert_eq!(s.after(k, false), vec![Inject::Release(SHIFT)]);
        }
        tap(&mut s, SHIFT);
        assert!(s.before(C, true).is_empty());
    }

    #[test]
    fn real_chord_does_not_latch() {
        let mut s = StickyKeys::default();
        s.before(CTRL, true);
        s.after(CTRL, true);
        assert!(s.before(C, true).is_empty());
        s.after(C, true);
        s.before(C, false);
        s.after(C, false);
        s.before(CTRL, false);
        s.after(CTRL, false);
        assert!(s.is_idle());
    }

    #[test]
    fn two_latched_modifiers() {
        let mut s = StickyKeys::default();
        tap(&mut s, CTRL);
        tap(&mut s, SHIFT);
        assert_eq!(s.before(C, true), vec![Inject::Press(CTRL), Inject::Press(SHIFT)]);
        assert_eq!(s.after(C, false), vec![Inject::Release(CTRL), Inject::Release(SHIFT)]);
    }
}
