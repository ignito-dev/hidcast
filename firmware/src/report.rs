//! Pure report logic: per-interface pending queues (coalescing), wire
//! encodings for boot vs report protocol, the release epoch, and the
//! test-mode character map. No hardware access here: host unit tests live in
//! `crates/hidcast-proto/tests/firmware_report.rs` (which includes this file).

use core::sync::atomic::{AtomicU32, Ordering};

use heapless::Deque;
use hidcast_proto::hid::{KeyboardReport, MouseReport};

/// HID protocol selected by the host with SET_PROTOCOL (HID 1.11 §7.2.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Protocol {
    Boot = 0,
    Report = 1,
}

impl Protocol {
    pub const fn from_u8(v: u8) -> Self {
        if v == 0 { Protocol::Boot } else { Protocol::Report }
    }
}

// ------------------------------------------------------------ release epoch

/// Orders "release everything" with the command stream.
///
/// Every command is tagged with the epoch current when its source accepted
/// it (e.g. when a BLE frame was authenticated). Every release-all bumps the
/// epoch *synchronously*, before clearing the queues, and the dispatcher only
/// applies commands whose tag is still current. So once a release has
/// happened (link lost, watchdog, USB reset), nothing accepted before it can
/// reach USB, however the tasks involved get scheduled.
pub struct Epoch(AtomicU32);

impl Epoch {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    pub fn current(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }

    /// Invalidate every tag handed out so far.
    pub fn bump(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    pub fn is_current(&self, tag: u32) -> bool {
        tag == self.current()
    }
}

// ---------------------------------------------------------------- keyboard

/// Pending keyboard snapshots. Order matters (a press/release pair must not
/// be coalesced away), so this is a FIFO. A snapshot equal to the previous
/// one is dropped (the host already has that state); on overflow the oldest snapshot goes (the newest state always wins).
pub struct KbQueue {
    q: Deque<KeyboardReport, 32>,
    last: KeyboardReport,
}

impl KbQueue {
    pub const fn new() -> Self {
        Self { q: Deque::new(), last: KeyboardReport::EMPTY }
    }

    pub fn push(&mut self, r: KeyboardReport) {
        if r == self.last {
            return;
        }
        if self.q.is_full() {
            self.q.pop_front();
        }
        let _ = self.q.push_back(r);
        self.last = r;
    }

    pub fn pop(&mut self) -> Option<KeyboardReport> {
        self.q.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    /// Drop everything pending and queue an all-released report.
    pub fn release_all(&mut self) {
        self.q.clear();
        let _ = self.q.push_back(KeyboardReport::EMPTY);
        self.last = KeyboardReport::EMPTY;
    }
}

// ------------------------------------------------------------------- mouse

/// Pending mouse reports. Motion with unchanged buttons is merged into the
/// newest pending report (relative deltas add up), so a slow or stalled host
/// sees one larger move instead of a backlog. Button changes stay separate
/// so clicks are never lost, except on overflow where the newest state wins.
pub struct MouseQueue {
    q: Deque<MouseReport, 16>,
}

impl MouseQueue {
    pub const fn new() -> Self {
        Self { q: Deque::new() }
    }

    pub fn push(&mut self, m: MouseReport) {
        let full = self.q.is_full();
        if let Some(last) = self.q.back_mut() {
            if last.buttons == m.buttons
                && let Some(merged) = merge(last, &m)
            {
                *last = merged;
                return;
            }
            if full {
                *last = merge_saturating(last, &m);
                return;
            }
        }
        let _ = self.q.push_back(m);
    }

    pub fn pop(&mut self) -> Option<MouseReport> {
        self.q.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub fn release_all(&mut self) {
        self.q.clear();
        let _ = self.q.push_back(MOUSE_RELEASED);
    }
}

pub const MOUSE_RELEASED: MouseReport = MouseReport { buttons: 0, dx: 0, dy: 0, wheel: 0, pan: 0 };

fn merge(a: &MouseReport, b: &MouseReport) -> Option<MouseReport> {
    Some(MouseReport {
        buttons: b.buttons,
        dx: a.dx.checked_add(b.dx)?,
        dy: a.dy.checked_add(b.dy)?,
        wheel: a.wheel.checked_add(b.wheel)?,
        pan: a.pan.checked_add(b.pan)?,
    })
}

fn merge_saturating(a: &MouseReport, b: &MouseReport) -> MouseReport {
    MouseReport {
        buttons: b.buttons,
        dx: a.dx.saturating_add(b.dx),
        dy: a.dy.saturating_add(b.dy),
        wheel: a.wheel.saturating_add(b.wheel),
        pan: a.pan.saturating_add(b.pan),
    }
}

/// Largest per-axis delta one report can carry in `protocol`.
pub const fn mouse_chunk_limit(protocol: Protocol) -> i16 {
    match protocol {
        // Boot mouse: X/Y are i8; -128 is avoided for symmetry.
        Protocol::Boot => 127,
        // Our report descriptor: X/Y i16 with logical range ±32767.
        Protocol::Report => i16::MAX,
    }
}

/// Boot protocol mouse report: buttons, X i8, Y i8 (HID 1.11 Appendix B.2).
/// `c` must come from `take_chunk(mouse_chunk_limit(Boot))`. Wheel/pan are
/// not part of the boot format and are dropped.
pub fn mouse_boot_bytes(c: &MouseReport) -> [u8; 3] {
    let x = c.dx.clamp(-127, 127) as i8;
    let y = c.dy.clamp(-127, 127) as i8;
    [c.buttons & 0x1F, x as u8, y as u8]
}

pub const MOUSE_REPORT_LEN: usize = 7;

/// Report protocol mouse report matching [`crate::usb::descriptors::MOUSE`]:
/// buttons(5 bits + pad), X i16, Y i16, wheel i8, AC Pan i8.
pub fn mouse_report_bytes(c: &MouseReport) -> [u8; MOUSE_REPORT_LEN] {
    let x = c.dx.max(-32767).to_le_bytes();
    let y = c.dy.max(-32767).to_le_bytes();
    let wheel = c.wheel.max(-127);
    let pan = c.pan.max(-127);
    [c.buttons & 0x1F, x[0], x[1], y[0], y[1], wheel as u8, pan as u8]
}

// ------------------------------------------------- consumer / system control

pub const REPORT_ID_CONSUMER: u8 = 1;
pub const REPORT_ID_SYSTEM: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtlReport {
    Consumer(u16),
    System(u8),
}

impl CtlReport {
    /// Bytes on the wire, report ID first.
    pub fn encode(&self, buf: &mut [u8; 3]) -> usize {
        match *self {
            CtlReport::Consumer(u) => {
                let b = u.to_le_bytes();
                *buf = [REPORT_ID_CONSUMER, b[0], b[1]];
                3
            }
            CtlReport::System(u) => {
                buf[0] = REPORT_ID_SYSTEM;
                buf[1] = u;
                2
            }
        }
    }
}

pub struct CtlQueue {
    q: Deque<CtlReport, 8>,
    last_consumer: u16,
    last_system: u8,
}

impl CtlQueue {
    pub const fn new() -> Self {
        Self { q: Deque::new(), last_consumer: 0, last_system: 0 }
    }

    pub fn push(&mut self, r: CtlReport) {
        let dup = match r {
            CtlReport::Consumer(u) => core::mem::replace(&mut self.last_consumer, u) == u,
            CtlReport::System(u) => core::mem::replace(&mut self.last_system, u) == u,
        };
        if dup {
            return;
        }
        if self.q.is_full() {
            self.q.pop_front();
        }
        let _ = self.q.push_back(r);
    }

    pub fn pop(&mut self) -> Option<CtlReport> {
        self.q.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub fn release_all(&mut self) {
        self.q.clear();
        let _ = self.q.push_back(CtlReport::Consumer(0));
        let _ = self.q.push_back(CtlReport::System(0));
        self.last_consumer = 0;
        self.last_system = 0;
    }
}

// --------------------------------------------------------------- test mode

/// US-layout key for a printable ASCII char: (modifier bits, usage).
#[cfg_attr(not(feature = "test-mode"), allow(dead_code))]
pub fn ascii_to_key(c: char) -> Option<(u8, u8)> {
    use hidcast_proto::hid::modifier::LEFT_SHIFT;
    Some(match c {
        'a'..='z' => (0, 0x04 + (c as u8 - b'a')),
        'A'..='Z' => (LEFT_SHIFT, 0x04 + (c as u8 - b'A')),
        '1'..='9' => (0, 0x1E + (c as u8 - b'1')),
        '0' => (0, 0x27),
        '\n' => (0, 0x28),
        ' ' => (0, 0x2C),
        '-' => (0, 0x2D),
        '.' => (0, 0x37),
        '!' => (LEFT_SHIFT, 0x1E),
        _ => return None,
    })
}
