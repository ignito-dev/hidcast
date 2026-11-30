//! Review f0323d0, finding F4: an emergency release can leave a boot-protocol
//! drag running.
//!
//! `firmware/src/usb/hid.rs::mouse_writer` (lines 214-236) cannot be compiled
//! on the host (embassy-usb, nRF driver), so `Writer` below mirrors its loop
//! step by step around the *production* `MouseQueue`, `take_chunk`,
//! `mouse_chunk_limit` and `mouse_boot_bytes`. The release is the production
//! `MouseQueue::release_all`, which is all `cmd::release_all` /
//! `cmd::clear_queues` do to the mouse path.
//!
//! `release_after_first_write_releases_the_button` asserts the correct
//! behaviour and fails today. When the fix moves the in-flight remainder
//! somewhere a release can reach (e.g. into `MouseQueue`), point `Writer` at
//! that API instead of the local `cur`.

#![allow(unexpected_cfgs)]

#[allow(dead_code)]
#[path = "../../../firmware/src/report.rs"]
mod report;

use hidcast_proto::hid::MouseReport;
use report::{MouseQueue, Protocol, mouse_boot_bytes, mouse_chunk_limit, mouse_report_bytes};

const LEFT: u8 = 1;

/// Mirror of `mouse_writer`: one call = one `w.write()` (one USB report).
struct Writer {
    /// The `r` local of `mouse_writer`: popped from the queue, not yet fully written.
    cur: Option<MouseReport>,
}

impl Writer {
    fn new() -> Self {
        Self { cur: None }
    }

    /// The next USB report as (buttons, dx), or None when there is nothing to send.
    fn write_next(&mut self, q: &mut MouseQueue, proto: Protocol) -> Option<(u8, i16)> {
        // hid.rs:217: `let Some(mut r) = MOUSE.take(|q| q.pop())`, only once
        // the previous report's inner loop has finished.
        let mut r = match self.cur.take() {
            Some(r) => r,
            None => q.pop()?,
        };
        // hid.rs:225-229
        let chunk = r.take_chunk(mouse_chunk_limit(proto));
        let (buttons, dx) = match proto {
            Protocol::Boot => {
                let b = mouse_boot_bytes(&chunk);
                (b[0], b[1] as i8 as i16)
            }
            Protocol::Report => {
                let b = mouse_report_bytes(&chunk);
                (b[0], i16::from_le_bytes([b[1], b[2]]))
            }
        };
        // hid.rs:231: keep going with the same `r` while it has motion.
        if r.has_motion() {
            self.cur = Some(r);
        }
        Some((buttons, dx))
    }
}

/// The review's numbers: a full-scale move is legal on the wire, is also
/// reachable by the queue's own merging, and takes 259 boot reports.
#[test]
fn full_scale_drag_spans_259_boot_reports() {
    // One wire message.
    let mut q = MouseQueue::new();
    q.push(MouseReport { buttons: LEFT, dx: i16::MAX, dy: 0, wheel: 0, pan: 0 });
    let mut w = Writer::new();
    let mut n = 0;
    let mut total = 0i32;
    while let Some((buttons, dx)) = w.write_next(&mut q, Protocol::Boot) {
        assert_eq!(buttons, LEFT);
        total += dx as i32;
        n += 1;
    }
    assert_eq!((n, total), (259, 32767));

    // Many small moves merged while the writer is busy (a host that polls
    // slower than the user moves).
    let mut q = MouseQueue::new();
    for _ in 0..327 {
        q.push(MouseReport { buttons: LEFT, dx: 100, dy: 0, wheel: 0, pan: 0 });
    }
    let merged = q.pop().unwrap();
    assert_eq!((merged.buttons, merged.dx), (LEFT, 32700));
    assert!(q.is_empty(), "327 moves collapsed into one queue entry");

    // Report protocol carries the same move in one report: nothing is left
    // in the writer, so this finding is specific to boot protocol.
    let mut q = MouseQueue::new();
    q.push(MouseReport { buttons: LEFT, dx: i16::MAX, dy: 0, wheel: 0, pan: 0 });
    let mut w = Writer::new();
    assert_eq!(w.write_next(&mut q, Protocol::Report), Some((LEFT, i16::MAX)));
    assert!(w.cur.is_none());
}

/// The review's acceptance check: interrupt a multi-report drag after its
/// first USB write; the next report must release the button.
#[test]
fn release_after_first_write_releases_the_button() {
    let mut q = MouseQueue::new();
    q.push(MouseReport { buttons: LEFT, dx: i16::MAX, dy: 0, wheel: 0, pan: 0 });
    let mut w = Writer::new();
    assert_eq!(w.write_next(&mut q, Protocol::Boot), Some((LEFT, 127)));

    // cmd::release_all() / the in-band ReleaseAll, as far as the mouse goes.
    q.release_all();

    // How long the button stays down after the release, in USB reports.
    let mut held_after_release = 0;
    let mut moved_after_release = 0i32;
    let mut first = None;
    while let Some((buttons, dx)) = w.write_next(&mut q, Protocol::Boot) {
        first.get_or_insert(buttons);
        if buttons == 0 {
            break;
        }
        held_after_release += 1;
        moved_after_release += dx as i32;
    }
    assert_eq!(
        first,
        Some(0),
        "the first report after a release-all still has the button down; \
         {held_after_release} more reports ({moved_after_release} counts) drag before the release"
    );
}
