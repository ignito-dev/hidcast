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

/// Motion and button state waiting to go out as one or more reports.
#[derive(Clone, Copy, Debug, Default)]
struct PendingMouse {
    buttons: u8,
    dx: i32,
    dy: i32,
    wheel: i32,
    pan: i32,
}

impl PendingMouse {
    const fn new(buttons: u8) -> Self {
        Self { buttons, dx: 0, dy: 0, wheel: 0, pan: 0 }
    }

    fn has_motion(&self) -> bool {
        self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0
    }

    /// One report's worth. Motion beyond a report's range stays behind.
    fn take(&mut self) -> MouseReport {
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
        MouseReport {
            buttons: self.buttons,
            dx: take16(&mut self.dx),
            dy: take16(&mut self.dy),
            wheel: take8(&mut self.wheel),
            pan: take8(&mut self.pan),
        }
    }
}

/// Button changes [`MouseAccumulator`] keeps apart while nothing is sent.
const SEALED_MOUSE_REPORTS: usize = 16;

/// Accumulates mouse state between sends (host-side coalescing).
///
/// Motion adds up for as long as nothing is sent, so a slow link gets one
/// larger move instead of a backlog, and what a single report can't carry
/// stays for the next one.
///
/// Button changes must not add up the same way: a press and its release
/// would cancel out and the target would never see the click. So when a
/// button changes back while its previous change is still unsent, the
/// pending report is sealed (kept as it is, with the motion made up to that
/// point) and a new one is started. [`take`](Self::take) hands out sealed
/// reports first, oldest first. Changes of *different* buttons still share
/// one report.
#[derive(Clone, Debug, Default)]
pub struct MouseAccumulator {
    /// Reports closed by a later button change, oldest first.
    sealed: heapless::Deque<PendingMouse, SEALED_MOUSE_REPORTS>,
    /// The report still being added to. Its `buttons` are the current state.
    open: PendingMouse,
    /// Buttons whose state in `open` no report has carried yet.
    changed: u8,
}

impl MouseAccumulator {
    pub const fn new() -> Self {
        Self { sealed: heapless::Deque::new(), open: PendingMouse::new(0), changed: 0 }
    }

    pub fn add_motion(&mut self, dx: i32, dy: i32) {
        self.open.dx = self.open.dx.saturating_add(dx);
        self.open.dy = self.open.dy.saturating_add(dy);
    }

    pub fn add_scroll(&mut self, wheel: i32, pan: i32) {
        self.open.wheel = self.open.wheel.saturating_add(wheel);
        self.open.pan = self.open.pan.saturating_add(pan);
    }

    pub fn set_button(&mut self, mask: u8, down: bool) {
        let new = if down { self.open.buttons | mask } else { self.open.buttons & !mask };
        let toggled = new ^ self.open.buttons;
        if toggled == 0 {
            return;
        }
        // Undoing a change the target hasn't seen would erase it: seal that
        // report first. With no room left the newest state replaces the
        // pending one instead, so an edge is lost but no button stays held.
        if toggled & self.changed != 0 && self.sealed.push_back(self.open).is_ok() {
            self.open = PendingMouse::new(new);
            self.changed = toggled;
        } else {
            self.open.buttons = new;
            self.changed |= toggled;
        }
    }

    /// The buttons held now (the state after everything pending).
    pub fn buttons(&self) -> u8 {
        self.open.buttons
    }

    pub fn is_pending(&self) -> bool {
        self.has_button_change() || self.open.has_motion()
    }

    /// A button change is waiting, not just motion. Unlike motion it has a
    /// place in the order of other input: a click made before a key press
    /// must reach the target before it.
    pub fn has_button_change(&self) -> bool {
        !self.sealed.is_empty() || self.changed != 0
    }

    /// Take a report if anything is pending. Motion beyond the report's range
    /// stays queued for the next call.
    pub fn take(&mut self) -> Option<MouseReport> {
        if let Some(first) = self.sealed.front_mut() {
            let r = first.take();
            if !first.has_motion() {
                self.sealed.pop_front();
            }
            return Some(r);
        }
        if !self.is_pending() {
            return None;
        }
        self.changed = 0;
        Some(self.open.take())
    }

    /// Drop all motion and release all buttons (returns the release report).
    pub fn reset(&mut self) -> MouseReport {
        *self = Self::new();
        MouseReport::default()
    }
}

/// One discrete change of input state on its way to the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    Keyboard(KeyboardReport),
    /// Consumer usage now held (0 = none).
    Consumer(u16),
    /// System Control usage now held (0 = none).
    System(u8),
    /// A mouse report that carries a button change (and the motion made
    /// before it).
    Mouse(MouseReport),
}

/// Key and button transitions waiting to be sent, in the order they were
/// made (host side).
///
/// Motion can be added up while the link is busy; a press or a release
/// can't: merged with the next change, a quick tap would never reach the
/// target. So every change of the keyboard snapshot, the consumer usage and
/// the system usage is queued, and so are the mouse reports that carry a
/// button change when they have to keep their place among the others
/// ([`MouseAccumulator::has_button_change`]).
///
/// A value equal to the one the target ends up with anyway is dropped.
/// When all `N` places are taken the queue falls back to where each
/// interface ends up: the transitions in between are lost, but never the
/// final state, so nothing stays held.
#[derive(Clone, Debug)]
pub struct TransitionQueue<const N: usize> {
    q: heapless::Deque<Transition, N>,
    /// What the target holds once everything queued has been sent.
    kb: KeyboardReport,
    consumer: u16,
    system: u8,
}

impl<const N: usize> Default for TransitionQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> TransitionQueue<N> {
    pub const fn new() -> Self {
        // After falling back: one place per interface, plus the new entry.
        const { assert!(N >= 5) };
        Self { q: heapless::Deque::new(), kb: KeyboardReport::EMPTY, consumer: 0, system: 0 }
    }

    /// Would [`push`](Self::push) queue `t`, or does the target end up in
    /// that state anyway?
    pub fn changes(&self, t: &Transition) -> bool {
        match *t {
            Transition::Keyboard(r) => r != self.kb,
            Transition::Consumer(u) => u != self.consumer,
            Transition::System(u) => u != self.system,
            Transition::Mouse(_) => true,
        }
    }

    pub fn push(&mut self, t: Transition) {
        if !self.changes(&t) {
            return;
        }
        // Motion split over several reports, or taken at different times
        // with nothing queued in between: one report again if it fits.
        if let (Transition::Mouse(m), Some(Transition::Mouse(last))) = (&t, self.q.back_mut())
            && last.buttons == m.buttons
            && let Some(sum) = add_motion(last, m)
        {
            *last = sum;
            return;
        }
        if self.q.is_full() {
            self.fall_back();
        }
        let _ = self.q.push_back(t);
        match t {
            Transition::Keyboard(r) => self.kb = r,
            Transition::Consumer(u) => self.consumer = u,
            Transition::System(u) => self.system = u,
            Transition::Mouse(_) => {}
        }
    }

    pub fn pop(&mut self) -> Option<Transition> {
        self.q.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    /// The target holds nothing (it was told to release everything, or a new
    /// session starts): forget what is queued.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Replace everything queued with the state each interface ends in.
    fn fall_back(&mut self) {
        let (mut kb, mut consumer, mut system) = (false, false, false);
        let mut mouse: Option<MouseReport> = None;
        while let Some(t) = self.q.pop_front() {
            match t {
                Transition::Keyboard(_) => kb = true,
                Transition::Consumer(_) => consumer = true,
                Transition::System(_) => system = true,
                Transition::Mouse(m) => {
                    mouse = Some(match mouse {
                        Some(sum) => MouseReport {
                            buttons: m.buttons,
                            dx: sum.dx.saturating_add(m.dx).max(-i16::MAX),
                            dy: sum.dy.saturating_add(m.dy).max(-i16::MAX),
                            wheel: sum.wheel.saturating_add(m.wheel).max(-i8::MAX),
                            pan: sum.pan.saturating_add(m.pan).max(-i8::MAX),
                        },
                        None => m,
                    })
                }
            }
        }
        let ends = [
            kb.then_some(Transition::Keyboard(self.kb)),
            consumer.then_some(Transition::Consumer(self.consumer)),
            system.then_some(Transition::System(self.system)),
            mouse.map(Transition::Mouse),
        ];
        for t in ends.into_iter().flatten() {
            let _ = self.q.push_back(t);
        }
    }
}

/// `a` followed by `b` as one report, if the motion fits the range reports
/// use on the wire (symmetric: the most negative value is left out, as in
/// [`MouseAccumulator::take`]).
fn add_motion(a: &MouseReport, b: &MouseReport) -> Option<MouseReport> {
    Some(MouseReport {
        buttons: b.buttons,
        dx: a.dx.checked_add(b.dx).filter(|v| *v != i16::MIN)?,
        dy: a.dy.checked_add(b.dy).filter(|v| *v != i16::MIN)?,
        wheel: a.wheel.checked_add(b.wheel).filter(|v| *v != i8::MIN)?,
        pan: a.pan.checked_add(b.pan).filter(|v| *v != i8::MIN)?,
    })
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

    fn mouse(buttons: u8, dx: i16) -> MouseReport {
        MouseReport { buttons, dx, ..Default::default() }
    }

    fn drain(m: &mut MouseAccumulator) -> std::vec::Vec<MouseReport> {
        core::iter::from_fn(|| m.take()).collect()
    }

    #[test]
    fn click_between_two_sends_keeps_both_edges() {
        let mut m = MouseAccumulator::new();
        m.add_motion(5, 0);
        m.set_button(button::LEFT, true);
        m.add_motion(7, 0);
        m.set_button(button::LEFT, false);
        m.add_motion(1, 0);
        assert!(m.has_button_change());
        assert_eq!(m.buttons(), 0);
        // The press with the motion up to the release, then the release.
        assert_eq!(drain(&mut m), [mouse(button::LEFT, 12), mouse(0, 1)]);
        assert!(!m.is_pending());

        // A double click.
        for down in [true, false, true, false] {
            m.set_button(button::LEFT, down);
        }
        assert_eq!(drain(&mut m), [mouse(button::LEFT, 0), mouse(0, 0), mouse(button::LEFT, 0), mouse(0, 0)]);
    }

    #[test]
    fn changes_of_different_buttons_share_a_report() {
        let mut m = MouseAccumulator::new();
        m.set_button(button::LEFT, true);
        m.set_button(button::RIGHT, true);
        assert_eq!(drain(&mut m), [mouse(button::LEFT | button::RIGHT, 0)]);
        // The target has seen both presses, so the releases are new changes.
        m.set_button(button::LEFT, false);
        m.set_button(button::RIGHT, false);
        assert_eq!(drain(&mut m), [mouse(0, 0)]);
        // Right goes down and up while left's press is still waiting.
        m.set_button(button::LEFT, true);
        m.set_button(button::RIGHT, true);
        m.set_button(button::RIGHT, false);
        assert_eq!(drain(&mut m), [mouse(button::LEFT | button::RIGHT, 0), mouse(button::LEFT, 0)]);
    }

    #[test]
    fn motion_alone_is_not_a_button_change() {
        let mut m = MouseAccumulator::new();
        m.add_motion(3, 0);
        m.add_scroll(1, 0);
        assert!(m.is_pending());
        assert!(!m.has_button_change());
        // A sealed report with more motion than one report carries keeps its
        // place ahead of the release.
        m.set_button(button::LEFT, true);
        m.add_motion(40_000, 0);
        m.set_button(button::LEFT, false);
        let got = drain(&mut m);
        assert_eq!(got.iter().map(|r| r.buttons).collect::<std::vec::Vec<_>>(), [button::LEFT, button::LEFT, 0]);
        assert_eq!(got.iter().map(|r| r.dx as i32).sum::<i32>(), 40_003);
        assert_eq!(got[0].wheel, 1);
    }

    #[test]
    fn more_clicks_than_fit_never_leave_a_button_held() {
        let mut m = MouseAccumulator::new();
        for _ in 0..100 {
            m.set_button(button::LEFT, true);
            m.set_button(button::LEFT, false);
        }
        m.set_button(button::RIGHT, true);
        assert_eq!(m.buttons(), button::RIGHT);
        let got = drain(&mut m);
        assert!(got.len() <= SEALED_MOUSE_REPORTS + 1, "{} reports", got.len());
        assert_eq!(got.last().unwrap().buttons, button::RIGHT);
        // Reset drops what is sealed too.
        m.set_button(button::RIGHT, false);
        m.set_button(button::RIGHT, true);
        m.reset();
        assert!(!m.is_pending());
        assert_eq!(m.buttons(), 0);
    }

    fn key(u: u8) -> Transition {
        Transition::Keyboard(KeyboardReport { modifiers: 0, keys: [u, 0, 0, 0, 0, 0] })
    }

    const KEYS_UP: Transition = Transition::Keyboard(KeyboardReport::EMPTY);

    fn drain_queue<const N: usize>(q: &mut TransitionQueue<N>) -> std::vec::Vec<Transition> {
        core::iter::from_fn(|| q.pop()).collect()
    }

    #[test]
    fn transitions_keep_their_order_across_interfaces() {
        let mut q = TransitionQueue::<16>::new();
        let all = [
            key(4),
            KEYS_UP,
            Transition::Mouse(mouse(button::LEFT, 0)),
            Transition::Mouse(mouse(0, 0)),
            Transition::Consumer(0xE9),
            Transition::Consumer(0),
            key(5),
            KEYS_UP,
            key(5),
            Transition::System(0x82),
            KEYS_UP,
            Transition::System(0),
        ];
        for t in all {
            q.push(t);
        }
        assert_eq!(q.len(), all.len());
        assert_eq!(drain_queue(&mut q), all);
        assert!(q.is_empty());
    }

    #[test]
    fn state_the_target_ends_up_with_anyway_is_not_queued() {
        let mut q = TransitionQueue::<16>::new();
        // Nothing is held to begin with.
        for t in [KEYS_UP, Transition::Consumer(0), Transition::System(0)] {
            assert!(!q.changes(&t));
            q.push(t);
        }
        assert!(q.is_empty());
        q.push(key(4));
        q.push(key(4));
        assert_eq!(drain_queue(&mut q), [key(4)]);
        // Sent or not, the last value pushed is what the target ends up with.
        q.push(key(4));
        assert!(q.is_empty());
        // After a reset the target holds nothing again.
        q.reset();
        q.push(key(4));
        assert_eq!(drain_queue(&mut q), [key(4)]);
    }

    #[test]
    fn mouse_reports_with_the_same_buttons_merge_when_adjacent() {
        let mut q = TransitionQueue::<16>::new();
        q.push(Transition::Mouse(mouse(button::LEFT, 10)));
        q.push(Transition::Mouse(mouse(button::LEFT, 5)));
        q.push(Transition::Mouse(mouse(0, 1)));
        q.push(key(4));
        q.push(Transition::Mouse(mouse(0, 2)));
        // Too much for one report: kept apart.
        q.push(Transition::Mouse(mouse(0, i16::MAX)));
        assert_eq!(
            drain_queue(&mut q),
            [
                Transition::Mouse(mouse(button::LEFT, 15)),
                Transition::Mouse(mouse(0, 1)),
                key(4),
                Transition::Mouse(mouse(0, 2)),
                Transition::Mouse(mouse(0, i16::MAX)),
            ]
        );
    }

    #[test]
    fn full_queue_falls_back_to_the_final_state() {
        let mut q = TransitionQueue::<8>::new();
        q.push(Transition::Consumer(0xE9));
        q.push(Transition::Mouse(mouse(button::LEFT, 3)));
        for _ in 0..40 {
            q.push(key(4));
            q.push(KEYS_UP);
            assert!(q.len() <= 8);
        }
        q.push(key(5));
        q.push(Transition::Mouse(mouse(0, 4)));
        q.push(Transition::Consumer(0));
        q.push(KEYS_UP);
        let got = drain_queue(&mut q);
        // Whatever was dropped on the way, every interface ends released.
        let last = |f: fn(&Transition) -> bool| got.iter().rev().find(|t| f(t)).copied();
        assert_eq!(last(|t| matches!(t, Transition::Keyboard(_))), Some(KEYS_UP));
        assert_eq!(last(|t| matches!(t, Transition::Consumer(_))), Some(Transition::Consumer(0)));
        assert_eq!(last(|t| matches!(t, Transition::Mouse(_))), Some(Transition::Mouse(mouse(0, 4))));
        // The press the target was owed before the overflow still arrives.
        assert!(got.contains(&Transition::Mouse(mouse(button::LEFT, 3))), "{got:?}");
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
