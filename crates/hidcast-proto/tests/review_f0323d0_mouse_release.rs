//! Review f0323d0: an emergency release could leave a boot-protocol drag
//! running.
//!
//! A legal mouse report can carry a move of 32767 counts, which boot protocol
//! has to send as 259 reports of at most 127. `mouse_writer` used to take the
//! whole move out of the queue and send those reports from a local variable,
//! where no release-all could reach: after a link loss, the watchdog, a USB
//! suspend or the host's own ReleaseAll the pointer kept dragging, button
//! down, until the move was through.
//!
//! Now the writer takes one USB report at a time (`MouseQueue::pop_chunk`,
//! through `Outbox::mouse_next`) and the rest of the move stays in the queue,
//! where `release_all` drops it. The one report the writer holds while it
//! waits for the endpoint is voided by the release as well
//! (`Outbox::current`), so the next report on the wire is the all-released
//! one. These tests run that production code; only the endpoint write itself
//! (`firmware/src/usb/hid.rs::write_report`) cannot build on the host.

// report.rs uses the firmware's `test-mode` feature in a cfg_attr.
#![allow(unexpected_cfgs)]

#[allow(dead_code)]
#[path = "../../../firmware/src/delivery.rs"]
mod delivery;
#[allow(dead_code)]
#[path = "../../../firmware/src/report.rs"]
mod report;

use delivery::{Iface, Outbox, Release};
use hidcast_proto::hid::MouseReport;
use report::{MOUSE_RELEASED, MouseQueue, Protocol, mouse_boot_bytes, mouse_chunk_limit, mouse_report_bytes};

const LEFT: u8 = 1;
const RIGHT: u8 = 2;

fn drag(dx: i16) -> MouseReport {
    MouseReport { buttons: LEFT, dx, dy: 0, wheel: 0, pan: 0 }
}

/// The next USB report as `mouse_writer` encodes it: (buttons, dx).
fn write_next(q: &mut MouseQueue, proto: Protocol) -> Option<(u8, i16)> {
    let chunk = q.pop_chunk(mouse_chunk_limit(proto))?;
    Some(match proto {
        Protocol::Boot => {
            let b = mouse_boot_bytes(&chunk);
            (b[0], b[1] as i8 as i16)
        }
        Protocol::Report => {
            let b = mouse_report_bytes(&chunk);
            (b[0], i16::from_le_bytes([b[1], b[2]]))
        }
    })
}

/// The review's numbers: a full-scale move is legal on the wire, is also
/// reachable by the queue's own merging, and takes 259 boot reports.
#[test]
fn full_scale_drag_spans_259_boot_reports() {
    // One wire message.
    let mut q = MouseQueue::new();
    q.push(drag(i16::MAX));
    let mut n = 0;
    let mut total = 0i32;
    while let Some((buttons, dx)) = write_next(&mut q, Protocol::Boot) {
        assert_eq!(buttons, LEFT);
        total += dx as i32;
        n += 1;
        // All of it stays within reach of a release until the last report.
        assert_eq!(q.is_empty(), n == 259);
    }
    assert_eq!((n, total), (259, 32767));

    // Many small moves merged while the writer is busy (a host that polls
    // slower than the user moves).
    let mut q = MouseQueue::new();
    for _ in 0..327 {
        q.push(drag(100));
    }
    assert_eq!(q.len(), 1, "327 moves collapsed into one queue entry");
    assert_eq!(write_next(&mut q, Protocol::Report), Some((LEFT, 32700)));

    // Report protocol carries the same move in one report: the queue is
    // empty right away, so this finding is specific to boot protocol.
    let mut q = MouseQueue::new();
    q.push(drag(i16::MAX));
    assert_eq!(write_next(&mut q, Protocol::Report), Some((LEFT, i16::MAX)));
    assert!(q.is_empty());
}

/// The review's acceptance check: interrupt a multi-report drag after its
/// first USB write; the next report must release the button.
#[test]
fn release_after_first_write_releases_the_button() {
    let mut q = MouseQueue::new();
    q.push(drag(i16::MAX));
    assert_eq!(write_next(&mut q, Protocol::Boot), Some((LEFT, 127)));

    // cmd::release_all() / the in-band ReleaseAll, as far as the queue goes.
    q.release_all();

    assert_eq!(
        write_next(&mut q, Protocol::Boot),
        Some((0, 0)),
        "the first report after a release-all must have the button up and no motion"
    );
    assert_eq!(write_next(&mut q, Protocol::Boot), None, "and nothing of the drag follows");
}

/// The same through the outbox, for every way a release comes about, and
/// with the writer already holding the next report of the drag: that report
/// must be given up, not sent ahead of the release.
#[test]
fn every_release_stops_a_drag_at_the_report_in_hand() {
    let limit = mouse_chunk_limit(Protocol::Boot);
    type ReleaseFn = fn(&mut Outbox);
    let releases: [(&str, ReleaseFn); 5] = [
        ("link watchdog", |o| o.release_all(Release::Failsafe, 10)),
        ("host ReleaseAll", |o| o.release_all(Release::Host, 10)),
        ("link lost", |o| o.end_session(10)),
        ("USB suspend / reset / deconfiguration", |o| o.set_listening(false, 10)),
        // The target comes back at once: the drag must not come back with it.
        ("suspend and resume", |o| {
            o.set_listening(false, 10);
            o.set_listening(true, 11);
        }),
    ];
    for (what, release) in releases {
        let mut o = Outbox::new();
        o.set_listening(true, 0);
        o.mouse(drag(i16::MAX), 0);

        // First report: handed to the endpoint.
        let (first, token) = o.mouse_next(limit).unwrap();
        assert_eq!(first, drag(127));
        o.loaded(Iface::Mouse, token, 1);
        // Second report: the writer holds it and waits for the endpoint.
        let (second, token) = o.mouse_next(limit).unwrap();
        assert_eq!(second, drag(127));
        assert!(o.current(Iface::Mouse, token));

        release(&mut o);

        assert!(!o.current(Iface::Mouse, token), "{what}: the report in hand must be given up");
        o.set_listening(true, 12);
        let (next, token) = o.mouse_next(limit).unwrap();
        assert_eq!(next, MOUSE_RELEASED, "{what}: the next report releases the button");
        o.loaded(Iface::Mouse, token, 13);
        assert!(o.mouse_next(limit).is_none(), "{what}: nothing of the drag is left");
    }
}

/// Chunking in the queue keeps what the writer's own loop guaranteed: wheel
/// and pan go out once, with the first report, and a button change queued
/// behind a long move goes out after all of it.
#[test]
fn chunks_keep_wheel_on_the_first_report_and_buttons_in_order() {
    let mut q = MouseQueue::new();
    q.push(MouseReport { buttons: LEFT, dx: 300, dy: -10, wheel: 2, pan: -1 });
    q.push(MouseReport { buttons: RIGHT, dx: 5, dy: 0, wheel: 0, pan: 0 });
    let c1 = q.pop_chunk(127).unwrap();
    assert_eq!(c1, MouseReport { buttons: LEFT, dx: 127, dy: -10, wheel: 2, pan: -1 });
    let c2 = q.pop_chunk(127).unwrap();
    assert_eq!(c2, MouseReport { buttons: LEFT, dx: 127, dy: 0, wheel: 0, pan: 0 });
    let c3 = q.pop_chunk(127).unwrap();
    assert_eq!(c3, MouseReport { buttons: LEFT, dx: 46, dy: 0, wheel: 0, pan: 0 });
    let c4 = q.pop_chunk(127).unwrap();
    assert_eq!(c4, MouseReport { buttons: RIGHT, dx: 5, dy: 0, wheel: 0, pan: 0 });
    assert_eq!(q.pop_chunk(127), None);

    // A pure button change is one report, also with nothing to move.
    q.push(MouseReport { buttons: LEFT, dx: 0, dy: 0, wheel: 0, pan: 0 });
    assert_eq!(q.pop_chunk(127).unwrap().buttons, LEFT);
    assert!(q.is_empty());
}
