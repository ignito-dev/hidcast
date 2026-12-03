//! Two-finger scrolling from a precision touchpad's raw contacts.
//!
//! Windows hands a precision touchpad's scroll gesture straight to the
//! window under the pointer: it never passes the low-level mouse hook, so
//! the backend can neither swallow it nor forward it. While control is
//! taken, the Windows backend reads the touchpad's own reports instead
//! (Raw Input) and turns them into [`RawEvent::Scroll`](crate::RawEvent)
//! with the two pieces here, which know nothing about Windows:
//!
//! - [`FrameAssembler`] puts one frame of contacts back together. A
//!   touchpad in "hybrid" mode spreads a frame over several reports: the
//!   first carries the frame's contact count, the rest carry 0.
//! - [`TwoFingerScroll`] turns two fingers moving together into scroll
//!   units: nothing until they have moved [`ScrollConfig::start_mm`], then
//!   along the axis they started on, until they lift.

/// One finger on the touchpad, in millimetres from the pad's top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub id: u32,
    pub x: f32,
    pub y: f32,
}

/// Collects the contacts of one frame from one or more reports.
#[derive(Debug, Default)]
pub struct FrameAssembler {
    /// Finger slots the current frame still has to fill (0: no frame open).
    expected: usize,
    seen: usize,
    contacts: Vec<Contact>,
}

impl FrameAssembler {
    /// One report: `count` is its Contact Count (0 in a continuation
    /// report), `slots` its finger slots in order, each with its Tip Switch.
    /// Returns the frame's touching contacts once the frame is complete.
    pub fn report(&mut self, count: u32, slots: &[(Contact, bool)]) -> Option<Vec<Contact>> {
        if count > 0 {
            self.expected = count as usize;
            self.seen = 0;
            self.contacts.clear();
        }
        if self.expected == 0 {
            return None;
        }
        let take = (self.expected - self.seen).min(slots.len());
        self.contacts.extend(slots[..take].iter().filter(|(_, tip)| *tip).map(|(c, _)| *c));
        self.seen += take;
        if self.seen < self.expected {
            return None;
        }
        self.expected = 0;
        Some(std::mem::take(&mut self.contacts))
    }

    pub fn reset(&mut self) {
        self.expected = 0;
        self.seen = 0;
        self.contacts.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollConfig {
    /// Finger travel per wheel detent (120 units).
    pub mm_per_detent: f32,
    /// Travel before a scroll starts, so a two-finger tap doesn't scroll.
    pub start_mm: f32,
    /// Content follows the fingers (Windows' default for touchpads: "down
    /// motion scrolls up"). Off: the traditional direction.
    pub natural: bool,
}

impl Default for ScrollConfig {
    fn default() -> Self {
        Self { mm_per_detent: 5.0, start_mm: 1.5, natural: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Debug)]
struct Track {
    ids: [u32; 2],
    anchor: (f32, f32),
    last: (f32, f32),
    axis: Option<Axis>,
    rem: (f32, f32),
}

/// Two fingers moving together → scroll units (`v120`, `h120`, with the
/// signs of [`RawEvent::Scroll`](crate::RawEvent)).
#[derive(Debug, Default)]
pub struct TwoFingerScroll {
    pub cfg: ScrollConfig,
    track: Option<Track>,
}

impl TwoFingerScroll {
    pub fn new(cfg: ScrollConfig) -> Self {
        Self { cfg, track: None }
    }

    /// One complete frame. Anything but exactly two fingers ends a scroll.
    pub fn frame(&mut self, contacts: &[Contact]) -> (i32, i32) {
        let [a, b] = contacts else {
            self.track = None;
            return (0, 0);
        };
        let mut ids = [a.id, b.id];
        ids.sort_unstable();
        let c = ((a.x + b.x) / 2., (a.y + b.y) / 2.);
        let t = match &mut self.track {
            Some(t) if t.ids == ids => t,
            _ => {
                self.track = Some(Track { ids, anchor: c, last: c, axis: None, rem: (0., 0.) });
                return (0, 0);
            }
        };
        let (mut dx, mut dy) = (c.0 - t.last.0, c.1 - t.last.1);
        t.last = c;
        if t.axis.is_none() {
            let (tx, ty) = (c.0 - t.anchor.0, c.1 - t.anchor.1);
            if tx.hypot(ty) < self.cfg.start_mm {
                return (0, 0);
            }
            t.axis = Some(if ty.abs() >= tx.abs() { Axis::Vertical } else { Axis::Horizontal });
            // Count the travel from touch-down, not only this frame's.
            (dx, dy) = (tx, ty);
        }
        match t.axis {
            Some(Axis::Vertical) => dx = 0.,
            _ => dy = 0.,
        }
        // Fingers moving up (dy < 0) with natural scrolling move the content
        // up: that is scrolling down, a negative v120. Fingers moving left
        // move the content left: scrolling right, a positive h120.
        let per_mm = 120. / self.cfg.mm_per_detent.max(0.1);
        let sign = if self.cfg.natural { 1. } else { -1. };
        t.rem.0 += sign * dy * per_mm;
        t.rem.1 -= sign * dx * per_mm;
        let out = (t.rem.0.trunc(), t.rem.1.trunc());
        t.rem.0 -= out.0;
        t.rem.1 -= out.1;
        (out.0 as i32, out.1 as i32)
    }

    pub fn reset(&mut self) {
        self.track = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: u32, x: f32, y: f32) -> Contact {
        Contact { id, x, y }
    }

    fn two(y: f32) -> [Contact; 2] {
        [c(1, 30., y), c(2, 50., y)]
    }

    #[test]
    fn a_frame_in_one_report() {
        let mut f = FrameAssembler::default();
        let out = f.report(2, &[(c(1, 1., 1.), true), (c(2, 2., 2.), true), (c(0, 0., 0.), false)]);
        assert_eq!(out, Some(vec![c(1, 1., 1.), c(2, 2., 2.)]));
    }

    #[test]
    fn a_hybrid_frame_over_two_reports() {
        let mut f = FrameAssembler::default();
        assert_eq!(f.report(3, &[(c(1, 1., 1.), true), (c(2, 2., 2.), true)]), None);
        // The continuation has room for two, but only one belongs to the frame.
        let out = f.report(0, &[(c(3, 3., 3.), true), (c(9, 9., 9.), true)]);
        assert_eq!(out, Some(vec![c(1, 1., 1.), c(2, 2., 2.), c(3, 3., 3.)]));
        assert_eq!(f.report(0, &[(c(4, 4., 4.), true)]), None, "no frame open");
    }

    #[test]
    fn lifted_fingers_are_left_out() {
        let mut f = FrameAssembler::default();
        assert_eq!(f.report(2, &[(c(1, 1., 1.), true), (c(2, 2., 2.), false)]), Some(vec![c(1, 1., 1.)]));
        assert_eq!(f.report(1, &[(c(1, 1., 1.), false)]), Some(vec![]));
    }

    #[test]
    fn two_fingers_up_scroll_down_with_natural_scrolling() {
        let mut s = TwoFingerScroll::default();
        assert_eq!(s.frame(&two(40.)), (0, 0), "touch-down");
        assert_eq!(s.frame(&two(39.)), (0, 0), "inside the dead zone");
        // 2 mm from touch-down: started, and the whole 2 mm counts.
        assert_eq!(s.frame(&two(38.)), (-48, 0));
        assert_eq!(s.frame(&two(33.)), (-120, 0), "5 mm = one detent");
    }

    #[test]
    fn traditional_direction_flips_both_axes() {
        let mut s = TwoFingerScroll::new(ScrollConfig { natural: false, ..Default::default() });
        s.frame(&two(40.));
        assert_eq!(s.frame(&two(35.)), (120, 0));
        let mut h = TwoFingerScroll::new(ScrollConfig { natural: false, ..Default::default() });
        h.frame(&[c(1, 30., 40.), c(2, 50., 40.)]);
        assert_eq!(h.frame(&[c(1, 25., 40.), c(2, 45., 40.)]), (0, -120), "left: scroll left");
    }

    #[test]
    fn locked_to_the_axis_it_started_on() {
        let mut s = TwoFingerScroll::default();
        s.frame(&[c(1, 30., 40.), c(2, 50., 40.)]);
        // Mostly sideways: horizontal, and fingers moving left scroll right.
        assert_eq!(s.frame(&[c(1, 25., 41.), c(2, 45., 41.)]), (0, 120));
        // Then straight down: still horizontal only.
        assert_eq!(s.frame(&[c(1, 25., 51.), c(2, 45., 51.)]), (0, 0));
    }

    #[test]
    fn fractions_carry_over() {
        let mut s = TwoFingerScroll::default();
        s.frame(&two(40.));
        assert_eq!(s.frame(&two(37.9)), (-50, 0), "2.1 mm = 50.4 units");
        assert_eq!(s.frame(&two(37.8)), (-2, 0), "0.4 carried + 2.4 = 2.8");
    }

    #[test]
    fn anything_but_two_fingers_ends_the_scroll() {
        let mut s = TwoFingerScroll::default();
        s.frame(&two(40.));
        s.frame(&two(30.));
        assert_eq!(s.frame(&[c(1, 30., 20.)]), (0, 0), "one finger");
        assert_eq!(s.frame(&two(20.)), (0, 0), "a new gesture starts over");
        assert_eq!(s.frame(&two(19.)), (0, 0), "with its own dead zone");
        // Different fingers: a new gesture too.
        let mut s = TwoFingerScroll::default();
        s.frame(&two(40.));
        assert_eq!(s.frame(&[c(1, 30., 30.), c(3, 50., 30.)]), (0, 0));
    }
}
