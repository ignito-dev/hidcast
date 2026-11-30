//! Host-side tests of the firmware's pure report logic
//! (`firmware/src/report.rs`, compiled here as-is: it only depends on
//! `heapless` and this crate). The firmware itself only builds for the
//! nRF52840, so this is where its queue / epoch logic gets unit-tested.

// report.rs uses the firmware's `test-mode` feature in a cfg_attr.
#![allow(unexpected_cfgs)]

#[allow(dead_code)]
#[path = "../../../firmware/src/report.rs"]
mod report;

use std::collections::VecDeque;

use hidcast_proto::hid::{KeyboardReport, MouseReport};
use report::{CtlQueue, CtlReport, Epoch, KbQueue, MouseQueue, Push};

const A_DOWN: KeyboardReport = KeyboardReport { modifiers: 0, keys: [0x04, 0, 0, 0, 0, 0] };
const B_DOWN: KeyboardReport = KeyboardReport { modifiers: 0, keys: [0x05, 0, 0, 0, 0, 0] };

/// Model of firmware/src/cmd.rs: sources tag commands with the epoch at
/// acceptance, the dispatcher applies only current ones, `release_all`
/// bumps the epoch and clears the queues, the in-band ReleaseAll only clears.
#[derive(Clone, Copy, Debug)]
enum Cmd {
    Kb(KeyboardReport),
    ReleaseAll,
}

struct Pipeline {
    epoch: Epoch,
    chan: VecDeque<(u32, Cmd)>,
    kb: KbQueue,
}

impl Pipeline {
    fn new() -> Self {
        Self { epoch: Epoch::new(), chan: VecDeque::new(), kb: KbQueue::new() }
    }
    fn submit(&mut self, tag: u32, c: Cmd) {
        if self.epoch.is_current(tag) {
            self.chan.push_back((tag, c));
        }
    }
    /// Failsafe release (link lost, watchdog, USB reset).
    fn release_all(&mut self) {
        self.epoch.bump();
        self.kb.release_all();
    }
    fn dispatch_all(&mut self) {
        while let Some((tag, c)) = self.chan.pop_front() {
            if self.epoch.is_current(tag) {
                match c {
                    Cmd::Kb(r) => {
                        self.kb.push(r);
                    }
                    Cmd::ReleaseAll => self.kb.release_all(),
                }
            }
        }
    }
    fn usb_reports(&mut self) -> Vec<KeyboardReport> {
        std::iter::from_fn(|| self.kb.pop()).collect()
    }
}

#[test]
fn key_down_queued_before_link_loss_never_reaches_usb() {
    let mut p = Pipeline::new();
    let e = p.epoch.current();
    p.submit(e, Cmd::Kb(A_DOWN));
    // Link lost before the dispatcher ran (embassy ran the BLE task first).
    p.release_all();
    p.dispatch_all();
    assert_eq!(p.usb_reports(), vec![KeyboardReport::EMPTY]);
}

#[test]
fn command_accepted_before_release_but_submitted_after_is_dropped() {
    let mut p = Pipeline::new();
    // Frame authenticated (epoch taken), then the watchdog fires while the
    // BLE task waits for room in the channel.
    let e = p.epoch.current();
    p.release_all();
    p.submit(e, Cmd::Kb(A_DOWN));
    p.dispatch_all();
    assert_eq!(p.usb_reports(), vec![KeyboardReport::EMPTY]);
}

#[test]
fn new_session_after_release_flows() {
    let mut p = Pipeline::new();
    p.release_all();
    p.usb_reports();
    let e = p.epoch.current();
    p.submit(e, Cmd::Kb(A_DOWN));
    p.dispatch_all();
    assert_eq!(p.usb_reports(), vec![A_DOWN]);
}

#[test]
fn in_band_release_all_keeps_later_commands() {
    let mut p = Pipeline::new();
    let e = p.epoch.current();
    p.submit(e, Cmd::Kb(A_DOWN));
    p.submit(e, Cmd::ReleaseAll);
    p.submit(e, Cmd::Kb(B_DOWN));
    p.dispatch_all();
    assert_eq!(p.usb_reports(), vec![KeyboardReport::EMPTY, B_DOWN]);
}

#[test]
fn epoch_wraps() {
    let e = Epoch::new();
    for _ in 0..3 {
        e.bump();
    }
    assert!(e.is_current(3));
    assert!(!e.is_current(2));
}

#[test]
fn kb_queue_drops_duplicates_and_overflows_oldest() {
    let mut q = KbQueue::new();
    q.push(A_DOWN);
    q.push(A_DOWN);
    assert_eq!(q.pop(), Some(A_DOWN));
    assert_eq!(q.pop(), None);
    for i in 0..40u8 {
        q.push(KeyboardReport { modifiers: 0, keys: [4 + (i % 2), 0, 0, 0, 0, 0] });
    }
    let all: Vec<_> = std::iter::from_fn(|| q.pop()).collect();
    assert_eq!(all.len(), 32);
    assert_eq!(all.last().unwrap().keys[0], 4 + (39 % 2));
}

#[test]
fn mouse_queue_merges_motion_and_keeps_clicks() {
    let mv = |dx| MouseReport { buttons: 0, dx, dy: 0, wheel: 0, pan: 0 };
    let mut q = MouseQueue::new();
    assert_eq!(q.push(mv(5)), Push::Queued);
    assert_eq!(q.push(mv(7)), Push::Merged);
    assert_eq!(q.push(MouseReport { buttons: 1, ..mv(0) }), Push::Queued);
    assert_eq!(q.pop_chunk(i16::MAX).unwrap().dx, 12);
    assert_eq!(q.pop_chunk(i16::MAX).unwrap().buttons, 1);
    q.push(mv(1));
    q.release_all();
    assert_eq!(q.pop_chunk(i16::MAX), Some(report::MOUSE_RELEASED));
    assert_eq!(q.pop_chunk(i16::MAX), None);
}

/// A full queue takes the newest report at the cost of an older one, and
/// says so: the delivery accounting has to know that something was lost.
#[test]
fn queues_report_overflow() {
    let mut kb = KbQueue::new();
    assert_eq!(kb.push(A_DOWN), Push::Queued);
    assert_eq!(kb.push(A_DOWN), Push::Merged);
    for i in 0..31u8 {
        assert_eq!(kb.push(KeyboardReport { modifiers: 0, keys: [5 + (i % 2), 0, 0, 0, 0, 0] }), Push::Queued);
    }
    assert_eq!(kb.push(A_DOWN), Push::Overflowed);
    assert_eq!(kb.len(), 32);

    let mut mouse = MouseQueue::new();
    for i in 0..16u8 {
        assert_eq!(mouse.push(MouseReport { buttons: i % 2, dx: 1, dy: 0, wheel: 0, pan: 0 }), Push::Queued);
    }
    assert_eq!(mouse.push(MouseReport { buttons: 0, dx: 1, dy: 0, wheel: 0, pan: 0 }), Push::Overflowed);
    assert_eq!(mouse.len(), 16);

    let mut ctl = CtlQueue::new();
    for i in 0..8u16 {
        assert_eq!(ctl.push(CtlReport::Consumer(0xE9 + i)), Push::Queued);
    }
    assert_eq!(ctl.push(CtlReport::Consumer(0xE9 + 7)), Push::Merged);
    assert_eq!(ctl.push(CtlReport::Consumer(0)), Push::Overflowed);
    assert_eq!(ctl.len(), 8);
}

#[test]
fn ctl_queue_release_all_clears() {
    let mut q = CtlQueue::new();
    q.push(CtlReport::Consumer(0xE9));
    q.release_all();
    assert_eq!(q.pop(), Some(CtlReport::Consumer(0)));
    assert_eq!(q.pop(), Some(CtlReport::System(0)));
    assert_eq!(q.pop(), None);
}
