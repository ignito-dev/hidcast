//! HID report types and state tracking (USB HID Usage Tables 1.5).
//!
//! The host sends *state snapshots*, never deltas for keys/buttons, so a lost
//! packet is corrected by the next one.

use serde::{Deserialize, Serialize};

/// Keyboard/Keypad page (0x07) usages for the modifier keys.
pub mod usage {
    pub const ERROR_ROLLOVER: u8 = 0x01;
    pub const LEFT_CTRL: u8 = 0xE0;
    pub const LEFT_SHIFT: u8 = 0xE1;
    pub const LEFT_ALT: u8 = 0xE2;
    pub const LEFT_GUI: u8 = 0xE3;
    pub const RIGHT_CTRL: u8 = 0xE4;
    pub const RIGHT_SHIFT: u8 = 0xE5;
    pub const RIGHT_ALT: u8 = 0xE6;
    pub const RIGHT_GUI: u8 = 0xE7;
    pub const DELETE: u8 = 0x4C;
    pub const ESCAPE: u8 = 0x29;
    pub const F12: u8 = 0x45;
}

/// Modifier bitmask as used in byte 0 of the boot keyboard report.
pub mod modifier {
    pub const LEFT_CTRL: u8 = 1 << 0;
    pub const LEFT_SHIFT: u8 = 1 << 1;
    pub const LEFT_ALT: u8 = 1 << 2;
    pub const LEFT_GUI: u8 = 1 << 3;
    pub const RIGHT_CTRL: u8 = 1 << 4;
    pub const RIGHT_SHIFT: u8 = 1 << 5;
    pub const RIGHT_ALT: u8 = 1 << 6;
    pub const RIGHT_GUI: u8 = 1 << 7;
}

/// Keyboard LED output report bits (host PC → keyboard).
pub mod led {
    pub const NUM_LOCK: u8 = 1 << 0;
    pub const CAPS_LOCK: u8 = 1 << 1;
    pub const SCROLL_LOCK: u8 = 1 << 2;
}

/// Generic Desktop page, System Control usages (sent on a separate interface).
pub mod system {
    pub const POWER_DOWN: u8 = 0x81;
    pub const SLEEP: u8 = 0x82;
    pub const WAKE_UP: u8 = 0x83;
}

pub fn is_modifier(usage: u8) -> bool {
    (usage::LEFT_CTRL..=usage::RIGHT_GUI).contains(&usage)
}

/// Boot-protocol compatible 6KRO keyboard state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardReport {
    pub modifiers: u8,
    pub keys: [u8; 6],
}

impl KeyboardReport {
    pub const EMPTY: Self = Self { modifiers: 0, keys: [0; 6] };

    /// The 8-byte boot keyboard input report: modifiers, reserved, 6 keys.
    pub fn to_boot_bytes(&self) -> [u8; 8] {
        let k = self.keys;
        [self.modifiers, 0, k[0], k[1], k[2], k[3], k[4], k[5]]
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::EMPTY
    }

    /// The same snapshot with Ctrl and GUI (⌘ / Win / Super) swapped on each
    /// side: LCTRL↔LGUI, RCTRL↔RGUI, in the modifier byte and in any key
    /// slot that holds a modifier usage (0xE0/0xE3/0xE4/0xE7). The
    /// Cmd↔Ctrl swap (PLAN.md §6a). Its own inverse.
    pub fn swap_ctrl_gui(&self) -> Self {
        use modifier as m;
        let b = self.modifiers;
        let keep = b & !(m::LEFT_CTRL | m::LEFT_GUI | m::RIGHT_CTRL | m::RIGHT_GUI);
        let mv = |from: u8, to: u8| if b & from != 0 { to } else { 0 };
        let modifiers = keep
            | mv(m::LEFT_CTRL, m::LEFT_GUI)
            | mv(m::LEFT_GUI, m::LEFT_CTRL)
            | mv(m::RIGHT_CTRL, m::RIGHT_GUI)
            | mv(m::RIGHT_GUI, m::RIGHT_CTRL);
        let keys = self.keys.map(|k| match k {
            usage::LEFT_CTRL => usage::LEFT_GUI,
            usage::LEFT_GUI => usage::LEFT_CTRL,
            usage::RIGHT_CTRL => usage::RIGHT_GUI,
            usage::RIGHT_GUI => usage::RIGHT_CTRL,
            k => k,
        });
        Self { modifiers, keys }
    }
}

/// Tracks pressed keyboard usages and produces snapshot reports.
///
/// Keeps press order so the 6 reported keys are the oldest six held; with more
/// than six non-modifier keys held, reports ErrorRollOver as the spec requires.
#[derive(Clone, Debug, Default)]
pub struct KeyboardState {
    modifiers: u8,
    pressed: heapless::Vec<u8, 16>,
    overflow: bool,
}

impl KeyboardState {
    pub const fn new() -> Self {
        Self { modifiers: 0, pressed: heapless::Vec::new(), overflow: false }
    }

    /// Returns true if the state changed.
    pub fn press(&mut self, usage: u8) -> bool {
        if usage == 0 {
            return false;
        }
        if is_modifier(usage) {
            let bit = 1 << (usage - usage::LEFT_CTRL);
            let changed = self.modifiers & bit == 0;
            self.modifiers |= bit;
            return changed;
        }
        if self.pressed.contains(&usage) {
            return false;
        }
        if self.pressed.push(usage).is_err() {
            self.overflow = true;
        }
        true
    }

    /// Returns true if the state changed.
    pub fn release(&mut self, usage: u8) -> bool {
        if is_modifier(usage) {
            let bit = 1 << (usage - usage::LEFT_CTRL);
            let changed = self.modifiers & bit != 0;
            self.modifiers &= !bit;
            return changed;
        }
        if let Some(i) = self.pressed.iter().position(|&u| u == usage) {
            self.pressed.remove(i);
            if self.pressed.len() < self.pressed.capacity() {
                self.overflow = false;
            }
            true
        } else {
            false
        }
    }

    pub fn is_pressed(&self, usage: u8) -> bool {
        if is_modifier(usage) {
            self.modifiers & (1 << (usage - usage::LEFT_CTRL)) != 0
        } else {
            self.pressed.contains(&usage)
        }
    }

    pub fn modifiers(&self) -> u8 {
        self.modifiers
    }

    pub fn any_pressed(&self) -> bool {
        self.modifiers != 0 || !self.pressed.is_empty()
    }

    /// Iterate over every pressed usage, modifiers included.
    pub fn pressed_usages(&self) -> impl Iterator<Item = u8> + '_ {
        (0..8u8)
            .filter(|b| self.modifiers & (1 << b) != 0)
            .map(|b| usage::LEFT_CTRL + b)
            .chain(self.pressed.iter().copied())
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn report(&self) -> KeyboardReport {
        let mut keys = [0u8; 6];
        if self.overflow || self.pressed.len() > 6 {
            keys = [usage::ERROR_ROLLOVER; 6];
        } else {
            keys[..self.pressed.len()].copy_from_slice(&self.pressed);
        }
        KeyboardReport { modifiers: self.modifiers, keys }
    }
}

/// Mouse buttons bitmask.
pub mod button {
    pub const LEFT: u8 = 1 << 0;
    pub const RIGHT: u8 = 1 << 1;
    pub const MIDDLE: u8 = 1 << 2;
    pub const BACK: u8 = 1 << 3;
    pub const FORWARD: u8 = 1 << 4;
}

/// Relative mouse report. Motion is a delta since the previous report;
/// `buttons` is absolute state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseReport {
    pub buttons: u8,
    pub dx: i16,
    pub dy: i16,
    /// Vertical wheel, detents, positive = away from user.
    pub wheel: i8,
    /// Horizontal scroll (AC Pan), detents, positive = right.
    pub pan: i8,
}

impl MouseReport {
    pub fn has_motion(&self) -> bool {
        self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0
    }

    /// Remove and return up to `limit` of motion on each axis (e.g. 127 for the
    /// boot mouse's i8 fields). Wheel/pan are taken whole on the first chunk.
    /// Call repeatedly until `!self.has_motion()`.
    pub fn take_chunk(&mut self, limit: i16) -> MouseReport {
        let limit = limit.max(1);
        let cx = self.dx.clamp(-limit, limit);
        let cy = self.dy.clamp(-limit, limit);
        self.dx -= cx;
        self.dy -= cy;
        let chunk = MouseReport {
            buttons: self.buttons,
            dx: cx,
            dy: cy,
            wheel: self.wheel,
            pan: self.pan,
        };
        self.wheel = 0;
        self.pan = 0;
        chunk
    }
}

/// Accumulates motion between sends (host-side coalescing) and keeps the
/// remainder when a single report can't carry it all.
#[derive(Clone, Copy, Debug, Default)]
pub struct MouseAccumulator {
    buttons: u8,
    buttons_dirty: bool,
    dx: i32,
    dy: i32,
    wheel: i32,
    pan: i32,
}

impl MouseAccumulator {
    pub const fn new() -> Self {
        Self { buttons: 0, buttons_dirty: false, dx: 0, dy: 0, wheel: 0, pan: 0 }
    }

    pub fn add_motion(&mut self, dx: i32, dy: i32) {
        self.dx = self.dx.saturating_add(dx);
        self.dy = self.dy.saturating_add(dy);
    }

    pub fn add_scroll(&mut self, wheel: i32, pan: i32) {
        self.wheel = self.wheel.saturating_add(wheel);
        self.pan = self.pan.saturating_add(pan);
    }

    pub fn set_button(&mut self, mask: u8, down: bool) {
        let new = if down { self.buttons | mask } else { self.buttons & !mask };
        if new != self.buttons {
            self.buttons = new;
            self.buttons_dirty = true;
        }
    }

    pub fn buttons(&self) -> u8 {
        self.buttons
    }

    pub fn is_pending(&self) -> bool {
        self.buttons_dirty || self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0
    }

    /// Take a report if anything is pending. Motion beyond the report's range
    /// stays queued for the next call.
    pub fn take(&mut self) -> Option<MouseReport> {
        if !self.is_pending() {
            return None;
        }
        fn take16(v: &mut i32) -> i16 {
            let c = (*v).clamp(i16::MIN as i32 + 1, i16::MAX as i32);
            *v -= c;
            c as i16
        }
        fn take8(v: &mut i32) -> i8 {
            let c = (*v).clamp(i8::MIN as i32 + 1, i8::MAX as i32);
            *v -= c;
            c as i8
        }
        self.buttons_dirty = false;
        Some(MouseReport {
            buttons: self.buttons,
            dx: take16(&mut self.dx),
            dy: take16(&mut self.dy),
            wheel: take8(&mut self.wheel),
            pan: take8(&mut self.pan),
        })
    }

    /// Drop all motion and release all buttons (returns the release report).
    pub fn reset(&mut self) -> MouseReport {
        *self = Self::new();
        MouseReport::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn swap_ctrl_gui() {
        use modifier as m;
        let r = |modifiers, keys| KeyboardReport { modifiers, keys };
        // ⌘C → Ctrl+C, and the other way round; Shift/Alt untouched.
        let cmd_c = r(m::LEFT_GUI, [0x06, 0, 0, 0, 0, 0]);
        assert_eq!(cmd_c.swap_ctrl_gui(), r(m::LEFT_CTRL, [0x06, 0, 0, 0, 0, 0]));
        let all = r(m::LEFT_CTRL | m::LEFT_SHIFT | m::RIGHT_GUI | m::RIGHT_ALT, [0; 6]);
        assert_eq!(all.swap_ctrl_gui(), r(m::LEFT_GUI | m::LEFT_SHIFT | m::RIGHT_CTRL | m::RIGHT_ALT, [0; 6]));
        let both = r(m::LEFT_CTRL | m::LEFT_GUI, [0; 6]);
        assert_eq!(both.swap_ctrl_gui(), both);
        // Modifier usages in the key array follow too.
        let ks = r(0, [usage::LEFT_CTRL, usage::LEFT_GUI, usage::RIGHT_CTRL, usage::RIGHT_GUI, usage::LEFT_ALT, 0x04]);
        assert_eq!(ks.swap_ctrl_gui().keys, [usage::LEFT_GUI, usage::LEFT_CTRL, usage::RIGHT_GUI, usage::RIGHT_CTRL, usage::LEFT_ALT, 0x04]);
        // Involution; rollover and empty pass through.
        for b in 0..=255u8 {
            let x = r(b, [0x04, usage::LEFT_GUI, 0, 0, 0, 0]);
            assert_eq!(x.swap_ctrl_gui().swap_ctrl_gui(), x);
            assert_eq!(x.swap_ctrl_gui().modifiers.count_ones(), b.count_ones());
        }
        assert_eq!(KeyboardReport::EMPTY.swap_ctrl_gui(), KeyboardReport::EMPTY);
        let roll = r(0, [usage::ERROR_ROLLOVER; 6]);
        assert_eq!(roll.swap_ctrl_gui(), roll);
    }

    use super::*;

    #[test]
    fn modifiers_and_keys() {
        let mut s = KeyboardState::new();
        assert!(s.press(usage::LEFT_CTRL));
        assert!(s.press(0x04)); // a
        assert!(!s.press(0x04));
        let r = s.report();
        assert_eq!(r.modifiers, modifier::LEFT_CTRL);
        assert_eq!(r.keys, [0x04, 0, 0, 0, 0, 0]);
        assert_eq!(r.to_boot_bytes(), [1, 0, 4, 0, 0, 0, 0, 0]);
        assert!(s.release(0x04));
        assert!(s.release(usage::LEFT_CTRL));
        assert!(s.report().is_empty());
        assert!(!s.any_pressed());
    }

    #[test]
    fn rollover() {
        let mut s = KeyboardState::new();
        for u in 4..11 {
            s.press(u);
        }
        assert_eq!(s.report().keys, [usage::ERROR_ROLLOVER; 6]);
        s.release(4);
        assert_eq!(s.report().keys, [5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn mouse_accumulator_splits_large_motion() {
        let mut m = MouseAccumulator::new();
        m.add_motion(40_000, -5);
        let a = m.take().unwrap();
        assert_eq!((a.dx, a.dy), (i16::MAX, -5));
        let b = m.take().unwrap();
        assert_eq!(b.dx as i32, 40_000 - i16::MAX as i32);
        assert!(m.take().is_none());
    }

    #[test]
    fn button_change_alone_is_pending() {
        let mut m = MouseAccumulator::new();
        m.set_button(button::LEFT, true);
        assert_eq!(m.take().unwrap().buttons, button::LEFT);
        assert!(m.take().is_none());
        m.set_button(button::LEFT, false);
        assert_eq!(m.take().unwrap().buttons, 0);
    }

    #[test]
    fn boot_chunks() {
        let mut r = MouseReport { buttons: 1, dx: 300, dy: -10, wheel: 2, pan: 0 };
        let c1 = r.take_chunk(127);
        assert_eq!((c1.dx, c1.dy, c1.wheel), (127, -10, 2));
        let c2 = r.take_chunk(127);
        assert_eq!((c2.dx, c2.dy, c2.wheel), (127, 0, 0));
        let c3 = r.take_chunk(127);
        assert_eq!(c3.dx, 46);
        assert!(!r.has_motion());
    }
}
