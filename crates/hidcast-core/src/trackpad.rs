//! A touch screen used as a trackpad (IOS_PLAN.md §3, Control).
//!
//! The platform hands over raw touches (an id, a phase, a position in
//! points, a millisecond clock); [`Trackpad`] turns them into mouse input
//! for the [`Driver`](crate::Driver):
//!
//! - one finger moves the pointer, scaled by [`TrackpadConfig::pointer_speed`];
//! - a tap is a left click, a two-finger tap a right click, a three-finger
//!   tap a middle click;
//! - two fingers dragged together scroll;
//! - tap, then touch again and move ("double-tap and hold") drags with the
//!   left button held. Tap twice for a double click.
//! - With [`TrackpadConfig::drag_lock`], lifting during a drag keeps the
//!   button held; the next drag carries on and a tap lets go.
//!
//! A touch that moves less than [`TrackpadConfig::tap_slop`] points sends no
//! motion, so a tap clicks where the pointer is. To tell a single tap from
//! the start of a drag, its click waits [`TrackpadConfig::double_tap_ms`] for
//! a second touch. That delay goes when [`TrackpadConfig::tap_drag`] is off.
//!
//! Sans-IO like the driver: call [`Trackpad::touch`] for each touch change
//! and [`Trackpad::tick`] from the platform's timer (it fires a waiting
//! click), then pass what [`Trackpad::poll`] returns on to the driver
//! ([`Trackpad::apply`] does both for a `Driver`).

use std::collections::VecDeque;

use hidcast_proto::hid::button;

use crate::Driver;
use crate::TargetOs;

/// Settings for one trackpad view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackpadConfig {
    /// Pointer counts (target pixels before the target's own acceleration)
    /// per point of finger travel.
    pub pointer_speed: f32,
    /// Points of two-finger travel per wheel detent.
    pub scroll_step: f32,
    /// The content follows the fingers, as on a phone: fingers moving down
    /// scroll up. The target's own scroll-direction setting still applies
    /// on top (see [`TrackpadConfig::for_target`]).
    pub natural_scroll: bool,
    /// Double-tap and hold drags. Costs every single tap a wait of
    /// `double_tap_ms` before it clicks.
    pub tap_drag: bool,
    /// Lifting during a drag keeps the button held until the next tap.
    pub drag_lock: bool,
    /// The longest touch that still counts as a tap.
    pub tap_ms: u64,
    /// How far (points) a finger may move and still tap.
    pub tap_slop: f32,
    /// How long after a tap a second touch turns it into a drag.
    pub double_tap_ms: u64,
}

impl Default for TrackpadConfig {
    fn default() -> Self {
        Self {
            pointer_speed: 1.5,
            scroll_step: 12.0,
            natural_scroll: true,
            tap_drag: true,
            drag_lock: false,
            tap_ms: 200,
            tap_slop: 10.0,
            double_tap_ms: 180,
        }
    }
}

impl TrackpadConfig {
    /// The defaults for a target. A Mac reverses the wheel itself
    /// ("natural scrolling", on by default in macOS), so the phone sends
    /// the plain direction there and the content still follows the fingers.
    pub fn for_target(os: TargetOs) -> Self {
        Self { natural_scroll: os != TargetOs::MacOs, ..Self::default() }
    }
}

/// What a touch is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Began,
    Moved,
    Ended,
    /// The system took the touch away (an incoming call, a system gesture).
    /// Never a tap.
    Cancelled,
}

/// Mouse input for the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// [`Driver::mouse_move`].
    Move { dx: i32, dy: i32 },
    /// [`Driver::mouse_button`], `mask` from [`hidcast_proto::hid::button`].
    Button { mask: u8, down: bool },
    /// [`Driver::scroll`]: detents, `wheel` > 0 away from the user, `pan` > 0 right.
    Scroll { wheel: i32, pan: i32 },
}

#[derive(Clone, Copy, Debug)]
struct Touch {
    id: u64,
    start: (f32, f32),
    last: (f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Not yet past the tap slop.
    Undecided,
    Pointer,
    Scroll,
    /// Four or more fingers: nothing until they are all up.
    Ignored,
}

/// Why the left button is held during a gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    None,
    /// The second touch of a double tap.
    FromTap,
    /// Picked up from drag lock.
    FromLock,
}

/// From the first finger down to the last finger up.
#[derive(Clone, Copy, Debug)]
struct Gesture {
    began_ms: u64,
    max_fingers: usize,
    moved: bool,
    cancelled: bool,
    kind: Kind,
    drag: Drag,
}

/// Between gestures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Between {
    Idle,
    /// A tap waits until `deadline` for a second touch.
    TapPending { deadline: u64 },
    /// Drag lock: the left button is held with no finger down.
    DragLocked,
}

/// The gesture state machine. See the module docs.
#[derive(Debug)]
pub struct Trackpad {
    cfg: TrackpadConfig,
    touches: Vec<Touch>,
    gesture: Option<Gesture>,
    between: Between,
    held: u8,
    motion_rem: (f32, f32),
    scroll_rem: (f32, f32),
    out: VecDeque<Action>,
}

impl Trackpad {
    pub fn new(cfg: TrackpadConfig) -> Self {
        Self {
            cfg,
            touches: Vec::new(),
            gesture: None,
            between: Between::Idle,
            held: 0,
            motion_rem: (0.0, 0.0),
            scroll_rem: (0.0, 0.0),
            out: VecDeque::new(),
        }
    }

    pub fn config(&self) -> TrackpadConfig {
        self.cfg
    }

    /// Takes effect from the next touch. Turning drag lock off lets go of
    /// a locked button.
    pub fn set_config(&mut self, cfg: TrackpadConfig) {
        self.cfg = cfg;
        if !cfg.drag_lock && self.between == Between::DragLocked {
            self.between = Between::Idle;
            self.release_button(button::LEFT);
        }
    }

    /// Buttons this trackpad holds down (for the status chips).
    pub fn held_buttons(&self) -> u8 {
        self.held
    }

    /// Drag lock is holding the button with no finger down.
    pub fn drag_locked(&self) -> bool {
        self.between == Between::DragLocked
    }

    /// When [`Trackpad::tick`] next has something to do, if ever.
    pub fn deadline(&self) -> Option<u64> {
        match self.between {
            Between::TapPending { deadline } => Some(deadline),
            _ => None,
        }
    }

    /// Let go of every held button and forget a waiting tap (the chip's ✕,
    /// or the app leaving the foreground). Fingers still down carry on, but
    /// without a button.
    pub fn release(&mut self) {
        self.between = Between::Idle;
        if let Some(g) = &mut self.gesture {
            g.drag = Drag::None;
        }
        for b in [button::LEFT, button::RIGHT, button::MIDDLE] {
            self.release_button(b);
        }
    }

    /// [`Trackpad::release`], and forget the fingers too (the view went away).
    pub fn reset(&mut self) {
        self.release();
        self.touches.clear();
        self.gesture = None;
        self.motion_rem = (0.0, 0.0);
        self.scroll_rem = (0.0, 0.0);
    }

    /// One touch changed. Positions are in points, in the view's
    /// coordinates (y down).
    pub fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, now_ms: u64) {
        match phase {
            TouchPhase::Began => self.began(id, (x, y), now_ms),
            TouchPhase::Moved => self.moved(id, (x, y)),
            TouchPhase::Ended => self.ended(id, now_ms, false),
            TouchPhase::Cancelled => self.ended(id, now_ms, true),
        }
    }

    /// Fire a waiting click once its time is up. Call it from the
    /// platform's timer (every 10 ms is plenty).
    pub fn tick(&mut self, now_ms: u64) {
        if let Between::TapPending { deadline } = self.between
            && now_ms >= deadline
        {
            self.between = Between::Idle;
            self.click(button::LEFT);
        }
    }

    /// The next action for the driver.
    pub fn poll(&mut self) -> Option<Action> {
        self.out.pop_front()
    }

    /// Hand every pending action to `driver`.
    pub fn apply(&mut self, driver: &mut Driver) {
        while let Some(a) = self.poll() {
            match a {
                Action::Move { dx, dy } => driver.mouse_move(dx, dy),
                Action::Button { mask, down } => driver.mouse_button(mask, down),
                Action::Scroll { wheel, pan } => driver.scroll(wheel, pan),
            }
        }
    }

    fn began(&mut self, id: u64, pos: (f32, f32), now: u64) {
        self.touches.retain(|t| t.id != id);
        self.touches.push(Touch { id, start: pos, last: pos });
        let n = self.touches.len();
        match &mut self.gesture {
            Some(g) => {
                g.max_fingers = g.max_fingers.max(n);
                // A drag keeps its button and stays a pointer gesture
                // whatever other fingers do.
                if g.drag == Drag::None && g.kind != Kind::Ignored {
                    g.kind = match n {
                        2 | 3 => Kind::Scroll,
                        _ => Kind::Ignored,
                    };
                }
            }
            None => {
                self.tick(now);
                let drag = match self.between {
                    Between::TapPending { .. } => {
                        self.press_button(button::LEFT);
                        Drag::FromTap
                    }
                    Between::DragLocked => Drag::FromLock,
                    Between::Idle => Drag::None,
                };
                self.between = Between::Idle;
                self.motion_rem = (0.0, 0.0);
                self.scroll_rem = (0.0, 0.0);
                self.gesture =
                    Some(Gesture { began_ms: now, max_fingers: 1, moved: false, cancelled: false, kind: Kind::Undecided, drag });
            }
        }
    }

    fn moved(&mut self, id: u64, pos: (f32, f32)) {
        let Some(g) = &mut self.gesture else { return };
        let Some(i) = self.touches.iter().position(|t| t.id == id) else { return };
        let t = &mut self.touches[i];
        let delta = (pos.0 - t.last.0, pos.1 - t.last.1);
        t.last = pos;
        let (sx, sy) = (pos.0 - t.start.0, pos.1 - t.start.1);
        if !g.moved && sx.hypot(sy) > self.cfg.tap_slop {
            g.moved = true;
            if g.kind == Kind::Undecided {
                g.kind = if self.touches.len() == 1 || g.drag != Drag::None { Kind::Pointer } else { Kind::Scroll };
            }
            // Motion starts here: the slop itself is not sent, so a near
            // tap never nudges the pointer.
            return;
        }
        let n = self.touches.len();
        match g.kind {
            Kind::Pointer if i == 0 => self.add_motion(delta),
            Kind::Scroll if n >= 2 => self.add_scroll((delta.0 / n as f32, delta.1 / n as f32)),
            _ => {}
        }
    }

    fn ended(&mut self, id: u64, now: u64, cancelled: bool) {
        let Some(i) = self.touches.iter().position(|t| t.id == id) else { return };
        self.touches.remove(i);
        let Some(g) = &mut self.gesture else { return };
        g.cancelled |= cancelled;
        if !self.touches.is_empty() {
            return;
        }
        let g = *g;
        self.gesture = None;
        let tap = !g.moved && !g.cancelled && now.saturating_sub(g.began_ms) <= self.cfg.tap_ms && g.kind != Kind::Ignored;
        match g.drag {
            Drag::FromTap if tap => {
                // Tap, tap: the button went down with this touch; up, then
                // the second click.
                self.release_button(button::LEFT);
                self.click(button::LEFT);
            }
            Drag::FromLock if tap => self.release_button(button::LEFT),
            Drag::FromTap | Drag::FromLock => {
                if self.cfg.drag_lock && g.moved && !g.cancelled {
                    self.between = Between::DragLocked;
                } else {
                    self.release_button(button::LEFT);
                }
            }
            Drag::None if tap => match g.max_fingers {
                1 if self.cfg.tap_drag => {
                    self.between = Between::TapPending { deadline: now + self.cfg.double_tap_ms };
                }
                1 => self.click(button::LEFT),
                2 => self.click(button::RIGHT),
                3 => self.click(button::MIDDLE),
                _ => {}
            },
            Drag::None => {}
        }
    }

    fn add_motion(&mut self, (dx, dy): (f32, f32)) {
        let s = self.cfg.pointer_speed;
        let (x, y) = take_whole(&mut self.motion_rem, (dx * s, dy * s));
        if x == 0 && y == 0 {
            return;
        }
        if let Some(Action::Move { dx, dy }) = self.out.back_mut() {
            *dx += x;
            *dy += y;
        } else {
            self.out.push_back(Action::Move { dx: x, dy: y });
        }
    }

    fn add_scroll(&mut self, (dx, dy): (f32, f32)) {
        let step = self.cfg.scroll_step.max(1.0);
        // Natural: fingers down → content down → wheel away from the user
        // (> 0); fingers right → content right → pan left (< 0).
        let sign = if self.cfg.natural_scroll { 1.0 } else { -1.0 };
        let (pan, wheel) = take_whole(&mut self.scroll_rem, (-sign * dx / step, sign * dy / step));
        if wheel == 0 && pan == 0 {
            return;
        }
        if let Some(Action::Scroll { wheel: w, pan: p }) = self.out.back_mut() {
            *w += wheel;
            *p += pan;
        } else {
            self.out.push_back(Action::Scroll { wheel, pan });
        }
    }

    fn press_button(&mut self, mask: u8) {
        if self.held & mask == 0 {
            self.held |= mask;
            self.out.push_back(Action::Button { mask, down: true });
        }
    }

    fn release_button(&mut self, mask: u8) {
        if self.held & mask != 0 {
            self.held &= !mask;
            self.out.push_back(Action::Button { mask, down: false });
        }
    }

    fn click(&mut self, mask: u8) {
        self.release_button(mask);
        self.out.push_back(Action::Button { mask, down: true });
        self.out.push_back(Action::Button { mask, down: false });
    }
}

/// Add `d` to the remainder and take out the whole counts, keeping the
/// fraction for next time (so slow movement still adds up).
fn take_whole(rem: &mut (f32, f32), d: (f32, f32)) -> (i32, i32) {
    rem.0 += d.0;
    rem.1 += d.1;
    let x = rem.0.trunc();
    let y = rem.1.trunc();
    rem.0 -= x;
    rem.1 -= y;
    (x as i32, y as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::*;

    const L: u8 = button::LEFT;
    const R: u8 = button::RIGHT;

    fn down(mask: u8) -> Action {
        Action::Button { mask, down: true }
    }
    fn up(mask: u8) -> Action {
        Action::Button { mask, down: false }
    }

    fn pad(cfg: TrackpadConfig) -> Trackpad {
        Trackpad::new(cfg)
    }

    fn drain(p: &mut Trackpad) -> Vec<Action> {
        std::iter::from_fn(|| p.poll()).collect()
    }

    /// One finger: down at `t`, `steps` moves of (dx, dy), up `dur` ms later.
    fn stroke(p: &mut Trackpad, id: u64, t: u64, dur: u64, steps: u32, (dx, dy): (f32, f32)) {
        p.touch(id, Began, 100.0, 100.0, t);
        let (mut x, mut y) = (100.0, 100.0);
        for k in 1..=steps {
            x += dx;
            y += dy;
            p.touch(id, Moved, x, y, t + dur * k as u64 / (steps as u64 + 1));
        }
        p.touch(id, Ended, x, y, t + dur);
    }

    fn tap(p: &mut Trackpad, id: u64, t: u64) {
        stroke(p, id, t, 50, 0, (0.0, 0.0));
    }

    fn moves(a: &[Action]) -> (i32, i32) {
        a.iter().fold((0, 0), |(x, y), a| match a {
            Action::Move { dx, dy } => (x + dx, y + dy),
            _ => (x, y),
        })
    }

    fn scrolls(a: &[Action]) -> (i32, i32) {
        a.iter().fold((0, 0), |(w, p), a| match a {
            Action::Scroll { wheel, pan } => (w + wheel, p + pan),
            _ => (w, p),
        })
    }

    #[test]
    fn one_finger_moves_the_pointer_past_the_slop() {
        let mut p = pad(TrackpadConfig { pointer_speed: 2.0, ..Default::default() });
        // 3 points: inside the slop, nothing moves.
        p.touch(1, Began, 0.0, 0.0, 0);
        p.touch(1, Moved, 3.0, 0.0, 10);
        assert_eq!(drain(&mut p), []);
        // Past it: the slop is swallowed, then every point counts twice.
        p.touch(1, Moved, 12.0, 0.0, 20);
        assert_eq!(drain(&mut p), []);
        p.touch(1, Moved, 22.0, -5.0, 30);
        p.touch(1, Moved, 32.0, -5.0, 40);
        assert_eq!(drain(&mut p), [Action::Move { dx: 40, dy: -10 }], "consecutive moves merge");
        p.touch(1, Ended, 32.0, -5.0, 50);
        assert_eq!(drain(&mut p), [], "a move is not a tap");
        assert_eq!(p.held_buttons(), 0);
    }

    #[test]
    fn slow_movement_adds_up() {
        let mut p = pad(TrackpadConfig { pointer_speed: 0.5, ..Default::default() });
        p.touch(1, Began, 0.0, 0.0, 0);
        p.touch(1, Moved, 20.0, 0.0, 10);
        let mut x = 20.0;
        for k in 0..10 {
            x += 0.5;
            p.touch(1, Moved, x, 0.0, 20 + k);
        }
        assert_eq!(moves(&drain(&mut p)), (2, 0), "ten quarter-counts make two");
    }

    #[test]
    fn a_tap_clicks_after_the_double_tap_wait() {
        let mut p = pad(TrackpadConfig::default());
        tap(&mut p, 1, 0);
        assert_eq!(drain(&mut p), [], "waits for a possible second touch");
        assert_eq!(p.deadline(), Some(50 + 180));
        p.tick(200);
        assert_eq!(drain(&mut p), []);
        p.tick(230);
        assert_eq!(drain(&mut p), [down(L), up(L)]);
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn without_tap_drag_a_tap_clicks_at_once() {
        let mut p = pad(TrackpadConfig { tap_drag: false, ..Default::default() });
        tap(&mut p, 1, 0);
        assert_eq!(drain(&mut p), [down(L), up(L)]);
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn small_wiggle_still_taps_but_long_presses_and_cancels_do_not() {
        let mut p = pad(TrackpadConfig { tap_drag: false, ..Default::default() });
        stroke(&mut p, 1, 0, 100, 3, (2.0, 1.0));
        assert_eq!(drain(&mut p), [down(L), up(L)], "6 points of wiggle");
        stroke(&mut p, 1, 1000, 400, 0, (0.0, 0.0));
        assert_eq!(drain(&mut p), [], "held too long");
        p.touch(1, Began, 0.0, 0.0, 2000);
        p.touch(1, Cancelled, 0.0, 0.0, 2050);
        assert_eq!(drain(&mut p), [], "cancelled");
    }

    #[test]
    fn two_and_three_finger_taps() {
        let mut p = pad(TrackpadConfig::default());
        p.touch(1, Began, 0.0, 0.0, 0);
        p.touch(2, Began, 40.0, 0.0, 20);
        p.touch(1, Ended, 0.0, 0.0, 90);
        assert_eq!(drain(&mut p), []);
        p.touch(2, Ended, 40.0, 0.0, 100);
        assert_eq!(drain(&mut p), [down(R), up(R)], "right click, no wait");
        for id in 1..=3 {
            p.touch(id, Began, id as f32 * 30.0, 0.0, 1000);
        }
        for id in 1..=3 {
            p.touch(id, Ended, id as f32 * 30.0, 0.0, 1080);
        }
        assert_eq!(drain(&mut p), [down(button::MIDDLE), up(button::MIDDLE)]);
        for id in 1..=4 {
            p.touch(id, Began, id as f32 * 30.0, 0.0, 2000);
        }
        for id in 1..=4 {
            p.touch(id, Ended, id as f32 * 30.0, 0.0, 2080);
        }
        p.tick(5000);
        assert_eq!(drain(&mut p), [], "four fingers do nothing");
    }

    fn two_finger_drag(p: &mut Trackpad, (dx, dy): (f32, f32), steps: u32) -> Vec<Action> {
        p.touch(1, Began, 100.0, 100.0, 0);
        p.touch(2, Began, 140.0, 100.0, 5);
        let mut pos = [(100.0, 100.0), (140.0, 100.0)];
        for k in 0..steps {
            for (i, id) in [1u64, 2].into_iter().enumerate() {
                pos[i].0 += dx;
                pos[i].1 += dy;
                p.touch(id, Moved, pos[i].0, pos[i].1, 10 + k as u64);
            }
        }
        p.touch(1, Ended, pos[0].0, pos[0].1, 500);
        p.touch(2, Ended, pos[1].0, pos[1].1, 500);
        drain(p)
    }

    #[test]
    fn two_fingers_scroll_in_the_chosen_direction() {
        // 2 points per step, 30 steps = 60 points. Nothing scrolls until a
        // finger is past the 10-point slop; then 12 points per detent.
        let mut p = pad(TrackpadConfig::default());
        let a = two_finger_drag(&mut p, (0.0, 2.0), 30);
        assert!(a.iter().all(|a| matches!(a, Action::Scroll { .. })), "{a:?}");
        let (wheel, pan) = scrolls(&a);
        assert_eq!(pan, 0);
        assert!((3..=5).contains(&wheel), "fingers down, natural: wheel away from the user, got {wheel}");

        let mut p = pad(TrackpadConfig { natural_scroll: false, ..Default::default() });
        let (wheel, _) = scrolls(&two_finger_drag(&mut p, (0.0, 2.0), 30));
        assert!(wheel < 0, "{wheel}");

        let mut p = pad(TrackpadConfig::default());
        let (wheel, pan) = scrolls(&two_finger_drag(&mut p, (2.0, 0.0), 30));
        assert_eq!(wheel, 0);
        assert!(pan < 0, "fingers right, natural: pan left, got {pan}");
    }

    #[test]
    fn a_second_finger_turns_pointing_into_scrolling() {
        let mut p = pad(TrackpadConfig::default());
        p.touch(1, Began, 0.0, 0.0, 0);
        p.touch(1, Moved, 30.0, 0.0, 10);
        p.touch(1, Moved, 40.0, 0.0, 20);
        assert_eq!(moves(&drain(&mut p)), (15, 0));
        p.touch(2, Began, 80.0, 0.0, 30);
        for k in 1..=20 {
            p.touch(1, Moved, 40.0, k as f32 * 3.0, 30 + k);
            p.touch(2, Moved, 80.0, k as f32 * 3.0, 30 + k);
        }
        // One finger left behind does nothing until it too lifts.
        p.touch(2, Ended, 80.0, 60.0, 60);
        p.touch(1, Moved, 40.0, 200.0, 70);
        p.touch(1, Ended, 40.0, 200.0, 80);
        let a = drain(&mut p);
        assert_eq!(moves(&a), (0, 0), "{a:?}");
        assert!(scrolls(&a).0 > 0, "{a:?}");
        p.tick(1000);
        assert_eq!(drain(&mut p), [], "no click");
    }

    #[test]
    fn double_tap_is_a_double_click() {
        let mut p = pad(TrackpadConfig::default());
        tap(&mut p, 1, 0);
        tap(&mut p, 2, 150);
        assert_eq!(drain(&mut p), [down(L), up(L), down(L), up(L)]);
        p.tick(1000);
        assert_eq!(drain(&mut p), []);
        assert_eq!(p.held_buttons(), 0);
    }

    #[test]
    fn double_tap_and_hold_drags() {
        let mut p = pad(TrackpadConfig::default());
        tap(&mut p, 1, 0);
        p.touch(2, Began, 100.0, 100.0, 150);
        assert_eq!(drain(&mut p), [down(L)], "the button goes down with the second touch");
        assert_eq!(p.held_buttons(), L);
        // A second finger during the drag neither scrolls nor clicks.
        p.touch(3, Began, 200.0, 100.0, 160);
        p.touch(2, Moved, 120.0, 100.0, 170);
        p.touch(2, Moved, 140.0, 100.0, 180);
        p.touch(3, Moved, 240.0, 100.0, 185);
        p.touch(3, Ended, 240.0, 100.0, 190);
        p.touch(2, Ended, 140.0, 100.0, 400);
        let a = drain(&mut p);
        assert_eq!(moves(&a), (30, 0), "{a:?}");
        assert_eq!(a.last(), Some(&up(L)));
        assert_eq!(p.held_buttons(), 0);
    }

    #[test]
    fn a_late_second_touch_is_a_new_gesture() {
        let mut p = pad(TrackpadConfig::default());
        tap(&mut p, 1, 0);
        // No tick came in time: the click goes out first, then this touch
        // moves the pointer without a button.
        stroke(&mut p, 2, 400, 200, 3, (12.0, 0.0));
        let a = drain(&mut p);
        assert_eq!(&a[..2], [down(L), up(L)]);
        assert_eq!(moves(&a), (36, 0), "the first 12 points are the slop");
        assert_eq!(p.held_buttons(), 0);
    }

    #[test]
    fn drag_lock_holds_until_a_tap() {
        let mut p = pad(TrackpadConfig { drag_lock: true, ..Default::default() });
        tap(&mut p, 1, 0);
        stroke(&mut p, 2, 100, 200, 3, (12.0, 0.0));
        assert_eq!(drain(&mut p)[0], down(L));
        assert!(p.drag_locked());
        assert_eq!(p.held_buttons(), L);
        // Carry on dragging.
        stroke(&mut p, 3, 1000, 200, 3, (0.0, 12.0));
        let a = drain(&mut p);
        assert_eq!(moves(&a), (0, 36));
        assert!(a.iter().all(|a| matches!(a, Action::Move { .. })), "{a:?}");
        assert!(p.drag_locked());
        // A tap lets go, at once.
        tap(&mut p, 4, 2000);
        assert_eq!(drain(&mut p), [up(L)]);
        assert!(!p.drag_locked());
        assert_eq!(p.deadline(), None, "that tap is used up");
    }

    #[test]
    fn turning_drag_lock_off_lets_go() {
        let mut p = pad(TrackpadConfig { drag_lock: true, ..Default::default() });
        tap(&mut p, 1, 0);
        stroke(&mut p, 2, 100, 200, 3, (12.0, 0.0));
        drain(&mut p);
        p.set_config(TrackpadConfig::default());
        assert_eq!(drain(&mut p), [up(L)]);
        assert!(!p.drag_locked());
    }

    #[test]
    fn release_lets_go_mid_drag() {
        let mut p = pad(TrackpadConfig::default());
        tap(&mut p, 1, 0);
        p.touch(2, Began, 100.0, 100.0, 100);
        p.touch(2, Moved, 130.0, 100.0, 110);
        drain(&mut p);
        p.release();
        assert_eq!(drain(&mut p), [up(L)]);
        // The finger carries on as a plain pointer and lifts without a click.
        p.touch(2, Moved, 140.0, 100.0, 120);
        p.touch(2, Ended, 140.0, 100.0, 130);
        let a = drain(&mut p);
        assert_eq!(moves(&a), (15, 0));
        assert!(a.iter().all(|a| matches!(a, Action::Move { .. })), "{a:?}");

        tap(&mut p, 3, 1000);
        p.reset();
        p.tick(5000);
        assert_eq!(drain(&mut p), [], "reset drops the waiting tap");
    }

    #[test]
    fn mac_targets_get_the_plain_wheel() {
        assert!(!TrackpadConfig::for_target(TargetOs::MacOs).natural_scroll);
        assert!(TrackpadConfig::for_target(TargetOs::Windows).natural_scroll);
        assert!(TrackpadConfig::for_target(TargetOs::Unknown).natural_scroll);
    }
}
