//! Host-side tests of the firmware's delivery accounting
//! (`firmware/src/delivery.rs`, compiled here as-is together with
//! `report.rs`): which reports reach the target, which are thrown away, and
//! when a `Sync` is acknowledged.
//!
//! The decisions are all in `delivery::Outbox`, which is the production
//! code. What cannot build on the host is the glue around it: the USB
//! endpoints and the writer tasks of `firmware/src/usb/hid.rs`. [`Sim`]
//! stands in for those, step for step:
//!
//! - an endpoint holds one packet and is free again once the target has
//!   collected it (embassy-nrf: `write` waits for the endpoint, loads the
//!   packet and returns);
//! - a writer asks the outbox for its next report, waits for the endpoint,
//!   and reports `loaded`; while it waits, a wake-up makes it check that its
//!   report is still current (`write_report`), and a keyboard repeat is
//!   given up for whatever is new (`kb_repeat`).

// report.rs uses the firmware's `test-mode` feature in a cfg_attr.
#![allow(unexpected_cfgs)]

#[allow(dead_code)]
#[path = "../../../firmware/src/delivery.rs"]
mod delivery;
#[allow(dead_code)]
#[path = "../../../firmware/src/report.rs"]
mod report;

use delivery::{Iface, KbStep, Outbox, Release, SYNC_WAIT_MS, STALL_MS, SyncPoll, Token};
use hidcast_proto::hid::{KeyboardReport, MouseReport};
use report::{CtlReport, MOUSE_RELEASED, Protocol, mouse_chunk_limit};

const UP: KeyboardReport = KeyboardReport::EMPTY;
const A: KeyboardReport = KeyboardReport { modifiers: 0, keys: [0x04, 0, 0, 0, 0, 0] };
const B: KeyboardReport = KeyboardReport { modifiers: 0, keys: [0x05, 0, 0, 0, 0, 0] };
const LEFT: u8 = 1;
const VOLUME_UP: u16 = 0x00E9;

const IFACES: [Iface; 3] = [Iface::Keyboard, Iface::Mouse, Iface::Control];

fn mv(buttons: u8, dx: i16) -> MouseReport {
    MouseReport { buttons, dx, dy: 0, wheel: 0, pan: 0 }
}

/// A packet on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pkt {
    Kb(KeyboardReport),
    Mouse(MouseReport),
    Ctl(CtlReport),
}

/// The write a writer task is waiting in.
#[derive(Clone, Copy)]
enum Write {
    Report(Pkt, Token),
    /// `kb_repeat`: the last keyboard report again.
    Repeat(Pkt),
}

/// The receiver between the dispatcher and the target: the production
/// [`Outbox`], plus stand-ins for the endpoints and the writer tasks.
struct Sim {
    o: Outbox,
    now: u64,
    /// The endpoints are enabled (the device is configured).
    enabled: bool,
    /// The packet each endpoint holds until the target collects it.
    ep: [Option<Pkt>; 3],
    writing: [Option<Write>; 3],
    /// `kb_writer`'s `last`.
    kb_last: KeyboardReport,
    mouse_protocol: Protocol,
    /// Everything the target collected, in order.
    wire: Vec<Pkt>,
}

impl Sim {
    /// Powered, but no target: nothing has enumerated the receiver.
    fn new() -> Self {
        Self {
            o: Outbox::new(),
            now: 1000,
            enabled: false,
            ep: [None; 3],
            writing: [None; 3],
            kb_last: UP,
            mouse_protocol: Protocol::Report,
            wire: Vec::new(),
        }
    }

    /// Plugged into a target that has enumerated it and collected the
    /// all-released reports of the reset, on the interfaces in `reads`.
    fn enumerated(reads: &[Iface]) -> Self {
        let mut s = Self::new();
        s.bus_reset();
        s.configure();
        s.polls(reads, 3);
        s.wire.clear();
        s
    }

    fn all() -> Self {
        Self::enumerated(&IFACES)
    }

    /// A BIOS: reads the boot keyboard and nothing else.
    fn keyboard_only() -> Self {
        Self::enumerated(&[Iface::Keyboard])
    }

    // ------------------------------------------------------ the USB side

    /// `usb::DeviceHandler::reset`, after the driver disabled the endpoints.
    fn bus_reset(&mut self) {
        self.enabled = false;
        self.ep = [None; 3];
        self.o.set_listening(false, self.now);
        self.settle();
    }

    /// SET_CONFIGURATION.
    fn configure(&mut self) {
        self.enabled = true;
        self.o.set_listening(true, self.now);
        self.settle();
    }

    fn suspend(&mut self) {
        self.o.set_listening(false, self.now);
        self.settle();
    }

    fn resume(&mut self) {
        self.o.set_listening(true, self.now);
        self.settle();
    }

    /// Run the writer tasks until each is waiting for something.
    fn settle(&mut self) {
        for iface in IFACES {
            let i = iface as usize;
            loop {
                // `w.ready()`: a writer does nothing while its endpoint is
                // disabled, and a write that was waiting comes back as an
                // error.
                if !self.enabled {
                    if let Some(Write::Report(_, token)) = self.writing[i].take() {
                        self.o.failed(iface, token, self.now);
                    }
                    break;
                }
                // The wake-up is looked at before the endpoint.
                match self.writing[i] {
                    Some(Write::Report(_, token)) if !self.o.current(iface, token) => self.writing[i] = None,
                    Some(Write::Repeat(_)) => self.writing[i] = None,
                    _ => {}
                }
                if self.writing[i].is_none() {
                    self.writing[i] = self.next(iface);
                }
                let Some(w) = self.writing[i] else { break };
                if self.ep[i].is_some() {
                    break;
                }
                self.writing[i] = None;
                match w {
                    Write::Report(p, token) => {
                        self.ep[i] = Some(p);
                        self.o.loaded(iface, token, self.now);
                        if let Pkt::Kb(r) = p {
                            self.kb_last = r;
                        }
                    }
                    Write::Repeat(p) => {
                        self.ep[i] = Some(p);
                        self.o.kb_confirmed(self.now);
                    }
                }
            }
        }
    }

    fn next(&mut self, iface: Iface) -> Option<Write> {
        match iface {
            Iface::Keyboard => match self.o.kb_next() {
                KbStep::Report(r, token) => Some(Write::Report(Pkt::Kb(r), token)),
                KbStep::Confirm => {
                    assert_eq!(self.kb_last, UP, "only the all-released report is ever repeated for a Sync");
                    Some(Write::Repeat(Pkt::Kb(UP)))
                }
                KbStep::Idle | KbStep::Hold => None,
            },
            Iface::Mouse => {
                let limit = mouse_chunk_limit(self.mouse_protocol);
                self.o.mouse_next(limit).map(|(m, token)| Write::Report(Pkt::Mouse(m), token))
            }
            Iface::Control => self.o.ctl_next().map(|(r, token)| Write::Report(Pkt::Ctl(r), token)),
        }
    }

    /// `kb_writer` with a finite idle rate, when the idle time is up.
    fn idle_repeat(&mut self) {
        let i = Iface::Keyboard as usize;
        assert!(matches!(self.o.kb_next(), KbStep::Idle), "only an idle keyboard repeats");
        if self.ep[i].is_none() {
            self.ep[i] = Some(Pkt::Kb(self.kb_last));
            self.o.kb_confirmed(self.now);
        }
    }

    // ---------------------------------------------------------- the target

    /// The target polls one endpoint (one IN token).
    fn poll(&mut self, iface: Iface) {
        if let Some(p) = self.ep[iface as usize].take() {
            self.wire.push(p);
        }
        self.settle();
    }

    /// The target polls `reads` every millisecond, `rounds` times.
    fn polls(&mut self, reads: &[Iface], rounds: usize) {
        for _ in 0..rounds {
            self.now += 1;
            for &iface in reads {
                self.poll(iface);
            }
        }
    }

    fn wait(&mut self, ms: u64) {
        self.now += ms;
        self.settle();
    }

    // ------------------------------------------------------------ the host

    fn kb(&mut self, r: KeyboardReport) {
        self.o.keyboard(r, self.now);
        self.settle();
    }

    fn mouse(&mut self, m: MouseReport) {
        self.o.mouse(m, self.now);
        self.settle();
    }

    fn consumer(&mut self, usage: u16) {
        self.o.control(CtlReport::Consumer(usage), self.now);
        self.settle();
    }

    fn sync(&mut self, n: u32) {
        self.o.sync(n, self.now);
        self.settle();
    }

    /// `HostMsg::ReleaseAll`.
    fn host_release(&mut self) {
        self.o.release_all(Release::Host, self.now);
        self.settle();
    }

    /// Link watchdog (the session goes on).
    fn failsafe(&mut self) {
        self.o.release_all(Release::Failsafe, self.now);
        self.settle();
    }

    /// Disconnect, or the Hello of a new session.
    fn end_session(&mut self) {
        self.o.end_session(self.now);
        self.settle();
    }

    fn ack(&mut self) -> SyncPoll {
        self.o.poll_sync(self.now)
    }

    /// The keyboard states the target saw, without repeats.
    fn typed(&self) -> Vec<KeyboardReport> {
        let mut out: Vec<KeyboardReport> = Vec::new();
        for p in &self.wire {
            if let Pkt::Kb(r) = *p
                && out.last() != Some(&r)
            {
                out.push(r);
            }
        }
        out
    }

    fn kb_wire(&self) -> Vec<KeyboardReport> {
        self.wire.iter().filter_map(|p| if let Pkt::Kb(r) = *p { Some(r) } else { None }).collect()
    }

    fn mouse_wire(&self) -> Vec<MouseReport> {
        self.wire.iter().filter_map(|p| if let Pkt::Mouse(m) = *p { Some(m) } else { None }).collect()
    }
}

// ------------------------------------------------------------ plain typing

#[test]
fn sync_without_reports_is_acknowledged_at_once() {
    let mut s = Sim::all();
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    assert_eq!(s.ack(), SyncPoll::Idle);
}

/// `hidcast --identify` on a receiver that hangs on a charger: there is no
/// target at all, and the Sync after Identify must still be answered.
#[test]
fn sync_without_reports_is_acknowledged_without_a_target() {
    let mut s = Sim::new();
    s.end_session();
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    // Same with a target that is asleep.
    let mut s = Sim::all();
    s.suspend();
    s.end_session();
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}

/// A key press is acknowledged when the endpoint has it. Its release is
/// acknowledged when the target has collected both.
#[test]
fn a_key_release_is_acknowledged_once_the_target_collected_it() {
    let mut s = Sim::all();
    s.kb(A);
    s.sync(1);
    assert_eq!(s.ep[0], Some(Pkt::Kb(A)));
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    s.kb(UP);
    s.sync(2);
    // The target has not asked for anything yet: the release cannot even be
    // handed over.
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.wait(50);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));

    s.poll(Iface::Keyboard);
    assert_eq!(s.ep[0], Some(Pkt::Kb(UP)));
    assert!(matches!(s.ack(), SyncPoll::Wait(_)), "with the endpoint is not with the target");

    s.poll(Iface::Keyboard);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    assert_eq!(s.typed(), [A, UP]);
}

/// A key press whose endpoint is still busy waits for it like anything else.
#[test]
fn a_key_press_waits_for_the_endpoint() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.poll(Iface::Keyboard);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}

#[test]
fn typing_is_paced_by_the_target_alone() {
    let mut s = Sim::all();
    let mut n = 0;
    let mut polls = Vec::new();
    for key in [A, B, A] {
        for r in [key, UP] {
            n += 1;
            s.kb(r);
            s.sync(n);
            let mut needed = 0;
            while s.ack() != SyncPoll::Ack(n) {
                s.polls(&IFACES, 1);
                needed += 1;
                assert!(needed <= 2);
            }
            polls.push(needed);
        }
    }
    assert_eq!(s.typed(), [A, UP, B, UP, A, UP]);
    // A press goes out as soon as the target has collected what the endpoint
    // held; a release needs the press collected, and then itself.
    assert_eq!(polls, [0, 2, 1, 2, 1, 2]);
}

/// Repeating a key-down could be taken for the key repeating (that is what
/// a HID idle rate is for). Whatever is being waited for, only the
/// all-released report is ever sent twice.
#[test]
fn a_key_down_is_never_repeated() {
    let mut s = Sim::all();
    let mut n = 0;
    for key in [A, B, A, A] {
        for r in [key, UP] {
            n += 1;
            s.kb(r);
            s.sync(n);
            s.polls(&IFACES, 4);
            assert_eq!(s.ack(), SyncPoll::Ack(n));
        }
    }
    let wire = s.kb_wire();
    assert_eq!(wire.iter().filter(|r| **r != UP).count(), 4, "{wire:?}");
    assert!(wire.windows(2).all(|w| w[0] != w[1] || w[0] == UP), "{wire:?}");
}

/// No `Sync` waiting, no repeats: live input looks on the wire as it always
/// did.
#[test]
fn reports_are_only_repeated_for_a_waiting_sync() {
    let mut s = Sim::all();
    for r in [A, UP, B, UP] {
        s.kb(r);
        s.polls(&IFACES, 3);
    }
    assert_eq!(s.kb_wire(), [A, UP, B, UP]);

    // A Sync that arrives later still finds out about the last report: the
    // endpoint takes the repeat at once, so the target must have collected
    // the original.
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    s.polls(&IFACES, 1);
    assert_eq!(s.kb_wire(), [A, UP, B, UP, UP]);

    // If the target has not collected it, the repeat has to wait, and so
    // does the Sync.
    s.kb(A);
    s.kb(UP);
    s.sync(2);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
}

/// A report that follows proves the same as a repeat, and must not queue up
/// behind one.
#[test]
fn a_following_report_replaces_the_repeat() {
    let mut s = Sim::all();
    s.kb(A);
    s.kb(UP);
    s.sync(1);
    s.poll(Iface::Keyboard);
    // The release is with the endpoint and its repeat is waiting behind it.
    assert_eq!(s.ep[0], Some(Pkt::Kb(UP)));
    assert!(matches!(s.writing[0], Some(Write::Repeat(_))));
    s.kb(B);
    s.sync(2);
    s.poll(Iface::Keyboard);
    assert_eq!(s.ep[0], Some(Pkt::Kb(B)), "the next key went out, not a second release");
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    s.poll(Iface::Keyboard);
    assert_eq!(s.kb_wire(), [A, UP, B]);
}

#[test]
fn an_idle_rate_repeat_confirms_too() {
    let mut s = Sim::all();
    s.kb(A);
    s.polls(&IFACES, 2);
    s.kb(UP);
    s.polls(&IFACES, 2);
    s.idle_repeat();
    s.sync(1);
    // Nothing left to find out: no extra repeat is sent for the Sync.
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    assert!(s.writing[0].is_none());
}

#[test]
fn syncs_are_answered_in_order() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    s.kb(UP);
    s.sync(2);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.polls(&IFACES, 3);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    assert_eq!(s.ack(), SyncPoll::Idle);
}

// ------------------------------------------------------- a stuck keyboard

/// The acceptance case: the target stops reading the keyboard between a key
/// press and its release. The release sits in the endpoint, the key stays
/// down on the target, and the job must not be told it worked.
#[test]
fn no_ack_when_the_target_stops_reading_between_press_and_release() {
    let mut s = Sim::all();
    s.kb(A);
    s.sync(1);
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    // The target stops polling. The endpoint still takes one more packet.
    s.polls(&IFACES, 1);
    assert_eq!(s.ep[0], None);
    s.kb(UP);
    s.sync(2);
    assert_eq!(s.ep[0], Some(Pkt::Kb(UP)), "handed to the endpoint");
    let SyncPoll::Wait(until) = s.ack() else { panic!("acknowledged a release the target never collected") };
    assert_eq!(until, s.now + SYNC_WAIT_MS, "nothing but the keyboard or the deadline decides this");

    s.wait(SYNC_WAIT_MS - 1);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.wait(1);
    assert_eq!(s.ack(), SyncPoll::Idle, "dropped unanswered: the host times out and reports the error");
    assert_eq!(s.typed(), [A], "the key is still down on the target");

    // The host gives up and releases. When the target reads again it gets
    // the release, and a later job works.
    s.host_release();
    s.polls(&IFACES, 3);
    assert_eq!(s.typed(), [A, UP]);
    s.kb(B);
    s.sync(3);
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(3));
}

/// Same, with the target gone before it collected the press. The press was
/// acknowledged when the endpoint took it; the job fails at the release,
/// which cannot even be handed over.
#[test]
fn no_ack_when_the_release_cannot_be_handed_over() {
    let mut s = Sim::all();
    s.kb(A);
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    assert_eq!(s.ep[0], Some(Pkt::Kb(A)));

    s.kb(UP);
    s.sync(2);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.wait(SYNC_WAIT_MS);
    assert_eq!(s.ack(), SyncPoll::Idle);
    assert_eq!(s.typed(), []);

    // What a release cannot take back: the press the endpoint already
    // holds. It goes out when the target reads again, with the all-released
    // report right behind it.
    s.host_release();
    s.polls(&IFACES, 3);
    assert_eq!(s.kb_wire(), [A, UP]);
}

/// A late delivery still counts, for as long as the host may be waiting.
#[test]
fn a_slow_target_is_waited_for() {
    let mut s = Sim::all();
    s.kb(A);
    s.kb(UP);
    s.sync(1);
    s.wait(SYNC_WAIT_MS - 10);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}

#[test]
fn keyboard_overflow_fails_the_waiting_sync() {
    let mut s = Sim::all();
    // The endpoint holds a report nobody collects.
    s.kb(B);
    s.kb(A);
    s.sync(1);
    for i in 0..40u8 {
        s.kb(KeyboardReport { modifiers: 0, keys: [0x10 + (i % 2), 0, 0, 0, 0, 0] });
    }
    assert_eq!(s.ack(), SyncPoll::Idle, "snapshots before the Sync were dropped for newer ones");
    // And a Sync right behind the overflow is not answered either.
    s.sync(2);
    assert_eq!(s.ack(), SyncPoll::Idle);
}

// ------------------------------------------------- a keyboard-only target

/// A BIOS reads the boot keyboard and never polls the other interfaces.
/// Their all-released reports (every new session queues some) sit there for
/// good, and typing must not care.
#[test]
fn keyboard_only_target_types_at_full_speed_from_the_first_sync() {
    let mut s = Sim::keyboard_only();
    // A new session; no time passes before the host starts typing.
    s.end_session();
    assert!(s.ep[1].is_some() && s.ep[2].is_some(), "mouse and control endpoints are stuck");

    let start = s.now;
    let mut n = 0;
    for key in [A, B] {
        for r in [key, UP] {
            n += 1;
            s.kb(r);
            s.sync(n);
            s.polls(&[Iface::Keyboard], 2);
            assert_eq!(s.ack(), SyncPoll::Ack(n));
        }
    }
    assert_eq!(s.typed(), [UP, A, UP, B, UP]);
    assert_eq!(s.now - start, 8, "paced by the keyboard polls only");
    assert!(s.wire.iter().all(|p| matches!(p, Pkt::Kb(_))));
}

/// The host did send mouse reports, to a target that ignores its mouse.
/// Typing still works: the mouse is recognised as unread.
#[test]
fn unread_mouse_neither_blocks_nor_fails_typing() {
    let mut s = Sim::keyboard_only();
    s.end_session();
    s.wait(STALL_MS);
    for _ in 0..50 {
        s.mouse(mv(0, 300));
        s.polls(&[Iface::Keyboard], 1);
    }
    s.kb(A);
    s.sync(1);
    s.polls(&[Iface::Keyboard], 2);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    // Not even when its queue overflows under a waiting Sync.
    s.kb(UP);
    s.sync(2);
    for i in 0..40 {
        s.mouse(mv(i % 2, i16::MAX));
    }
    s.polls(&[Iface::Keyboard], 2);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    assert_eq!(s.typed(), [UP, A, UP]);
}

/// The one time an unread interface costs anything: a report for it arrives
/// before it could be told apart from a slow one.
#[test]
fn an_interface_counts_as_unread_after_the_stall_time() {
    let mut s = Sim::new();
    s.bus_reset();
    s.configure();
    // The control endpoint took the first all-released report and has been
    // sitting on it since; the second one cannot follow.
    let stuck_since = s.now;
    s.polls(&[Iface::Keyboard], 30);
    // A new session's release is no progress either.
    s.end_session();
    s.consumer(VOLUME_UP);
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Wait(stuck_since + STALL_MS));
    s.wait(STALL_MS - 30);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    // From then on it is known, and costs nothing.
    s.consumer(0);
    s.sync(2);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
}

/// The end of a macro that held keys: ReleaseAll, then Sync. The release
/// goes to every interface, the unread ones included.
#[test]
fn host_release_then_sync_on_a_keyboard_only_target() {
    let mut s = Sim::keyboard_only();
    s.end_session();
    s.wait(STALL_MS);
    s.kb(A);
    s.sync(1);
    s.polls(&[Iface::Keyboard], 2);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    s.host_release();
    s.sync(2);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)), "the key is not up on the target yet");
    s.polls(&[Iface::Keyboard], 3);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    assert_eq!(s.typed(), [UP, A, UP]);
}

// ------------------------------------------------- mouse and control keys

/// On a target that does read them, mouse and control reports are waited
/// for like keyboard ones (up to the endpoint).
#[test]
fn mouse_and_control_reports_are_waited_for_on_a_target_that_reads_them() {
    let mut s = Sim::all();
    // Each endpoint holds an uncollected report.
    s.mouse(mv(0, 1));
    s.consumer(VOLUME_UP);
    s.mouse(mv(LEFT, 0));
    s.consumer(0);
    s.sync(1);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.poll(Iface::Mouse);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)), "the control key is still held");
    s.poll(Iface::Control);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}

#[test]
fn a_long_boot_protocol_move_is_waited_for_to_its_last_report() {
    let mut s = Sim::all();
    s.mouse_protocol = Protocol::Boot;
    s.mouse(mv(LEFT, 300));
    s.sync(1);
    // 127 + 127 + 46: the endpoint has the first, two more to go.
    s.polls(&IFACES, 1);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.polls(&IFACES, 1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    s.polls(&IFACES, 1);
    assert_eq!(s.mouse_wire(), [mv(LEFT, 127), mv(LEFT, 127), mv(LEFT, 46)]);
}

/// With the mouse in constant use on a slowly polling target its queue is
/// never empty. A Sync waits for the mouse reports that came before it, not
/// for the queue to run dry.
#[test]
fn a_sync_waits_only_for_what_came_before_it() {
    let mut s = Sim::all();
    s.mouse(mv(0, 1));
    s.mouse(mv(LEFT, 1));
    // The first report is with the endpoint, the click behind it is queued.
    s.kb(A);
    s.sync(1);
    // More mouse reports keep coming after the Sync.
    s.mouse(mv(0, 1));
    s.poll(Iface::Keyboard);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)), "the click before the Sync is not out yet");

    s.poll(Iface::Mouse);
    assert!(!s.o.handed_over(), "the mouse still has work");
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}

// ------------------------------------------------------------ release-all

/// A key-down the writer already holds, waiting for the endpoint, must not
/// be sent after a release: the next thing out is the all-released report.
#[test]
fn release_takes_back_the_report_waiting_for_the_endpoint() {
    for by in [Release::Failsafe, Release::Host] {
        let mut s = Sim::all();
        s.kb(B);
        s.kb(UP);
        s.kb(A);
        s.poll(Iface::Keyboard);
        // B went out, UP is with the endpoint, A is with the writer.
        assert_eq!((s.ep[0], s.kb_wire()), (Some(Pkt::Kb(UP)), vec![B]));
        let Some(Write::Report(Pkt::Kb(r), token)) = s.writing[0] else { panic!("writer not waiting") };
        assert_eq!(r, A);
        assert!(s.o.current(Iface::Keyboard, token));

        s.o.release_all(by, s.now);
        assert!(!s.o.current(Iface::Keyboard, token), "the writer is told to drop it");
        s.settle();
        s.polls(&IFACES, 3);
        // B, its release, and the all-released report of the release-all.
        assert_eq!(s.kb_wire(), [B, UP, UP], "A must never be sent");
    }
}

#[test]
fn release_fails_the_sync_waiting_for_what_it_dropped() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    s.failsafe();
    assert_eq!(s.ack(), SyncPoll::Idle, "A was dropped: no answer");
    // The host does not know. A Sync straight after is about the same lost
    // report.
    s.sync(2);
    assert_eq!(s.ack(), SyncPoll::Idle);
    // Once the host sends something new, Syncs are about that.
    s.kb(A);
    s.sync(3);
    s.polls(&IFACES, 3);
    assert_eq!(s.ack(), SyncPoll::Ack(3));
}

/// The link watchdog fires while a key press is still on its way to the
/// queue (`cmd.rs` drops it by its release epoch and says so). The Sync
/// behind it must not be answered.
#[test]
fn a_report_overtaken_by_a_failsafe_is_a_lost_report() {
    let mut s = Sim::all();
    s.failsafe();
    s.o.discarded();
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Idle);
    s.kb(A);
    s.sync(2);
    s.polls(&IFACES, 3);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
}

/// The host's own ReleaseAll replaces what it had pending. The Sync it had
/// waiting on that is not answered; the Sync after the release is, once the
/// release is on the target.
#[test]
fn host_release_all_then_sync() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    s.host_release();
    s.sync(2);
    assert!(matches!(s.ack(), SyncPoll::Wait(_)));
    s.polls(&IFACES, 3);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
    assert_eq!(s.ack(), SyncPoll::Idle, "Sync 1 was dropped, not answered late");
    assert_eq!(s.typed(), [B, UP]);
}

/// Failsafe releases with nothing of the host's pending (every new session
/// starts with one) leave Syncs alone.
#[test]
fn failsafe_release_with_nothing_pending_costs_nothing() {
    let mut s = Sim::keyboard_only();
    s.kb(A);
    s.polls(&[Iface::Keyboard], 2);
    s.failsafe();
    s.failsafe();
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
    s.polls(&[Iface::Keyboard], 2);
    assert_eq!(s.typed(), [A, UP]);
}

#[test]
fn link_loss_forgets_the_sessions_syncs() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(7);
    s.end_session();
    assert_eq!(s.ack(), SyncPoll::Idle);
    assert!(!s.o.sync_waiting());
    s.polls(&IFACES, 3);
    assert_eq!(s.typed(), [B, UP]);
    // The next session's numbers start over; nothing of the old one answers.
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Ack(1));

    // Not even a Sync that was ready and only waiting to be sent.
    s.sync(8);
    s.end_session();
    assert_eq!(s.ack(), SyncPoll::Idle);
}

/// A writer that still holds a token from before a release cannot touch the
/// accounting of the report that came after it.
#[test]
fn a_stale_token_accounts_for_nothing() {
    let mut o = Outbox::new();
    o.set_listening(true, 0);
    o.keyboard(A, 0);
    let KbStep::Report(_, old) = o.kb_next() else { panic!() };
    o.release_all(Release::Host, 1);
    let KbStep::Report(r, new) = o.kb_next() else { panic!() };
    assert_eq!(r, UP);
    assert!(!o.current(Iface::Keyboard, old));
    assert!(o.current(Iface::Keyboard, new));

    o.sync(1, 1);
    o.loaded(Iface::Keyboard, old, 2);
    o.failed(Iface::Keyboard, old, 2);
    assert!(o.current(Iface::Keyboard, new), "the all-released report is still the writer's to send");
    assert!(matches!(o.poll_sync(2), SyncPoll::Wait(_)));

    o.loaded(Iface::Keyboard, new, 3);
    assert!(!o.current(Iface::Keyboard, new));
    assert_eq!(o.kb_next(), KbStep::Confirm);
    o.kb_confirmed(4);
    // The release went to the other interfaces as well.
    assert!(matches!(o.poll_sync(4), SyncPoll::Wait(_)));
    let (_, token) = o.mouse_next(127).unwrap();
    o.loaded(Iface::Mouse, token, 4);
    while let Some((_, token)) = o.ctl_next() {
        o.loaded(Iface::Control, token, 4);
    }
    assert_eq!(o.poll_sync(4), SyncPoll::Ack(1));
    assert_eq!(o.kb_next(), KbStep::Idle);
}

#[test]
fn more_syncs_than_fit_go_unanswered() {
    let mut s = Sim::all();
    s.kb(A);
    for n in 1..=12 {
        s.sync(n);
    }
    s.polls(&IFACES, 2);
    let mut acked = Vec::new();
    while let SyncPoll::Ack(n) = s.ack() {
        acked.push(n);
    }
    assert_eq!(acked, [1, 2, 3, 4, 5, 6, 7, 8]);
}

// ------------------------------------------- suspend, enumeration, reset

/// Whatever is sent to a sleeping machine is dropped, not typed into it
/// when it wakes up.
#[test]
fn reports_for_a_suspended_target_are_dropped() {
    let mut s = Sim::all();
    s.kb(A);
    s.polls(&IFACES, 2);
    s.suspend();
    for i in 0..17u8 {
        s.kb(KeyboardReport { modifiers: 0, keys: [0x10 + i, 0, 0, 0, 0, 0] });
        s.kb(UP);
        s.mouse(mv(LEFT, 500));
    }
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Idle, "no answer for reports that were thrown away");
    assert_eq!(s.ep, [None; 3], "and nothing is handed to the endpoints while it sleeps");

    s.wait(60_000);
    s.resume();
    s.polls(&IFACES, 5);
    assert_eq!(s.typed(), [A, UP], "the release of the suspend, nothing else");
    assert_eq!(s.mouse_wire(), [MOUSE_RELEASED]);

    // Awake again: typing works, and the old loss is not held against it.
    s.kb(B);
    s.sync(2);
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(2));
}

/// A key held when the machine goes to sleep is released, and a Sync that
/// was waiting for it is not answered.
#[test]
fn suspend_releases_and_fails_what_was_pending() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    s.suspend();
    assert_eq!(s.ack(), SyncPoll::Idle);
    s.resume();
    s.polls(&IFACES, 3);
    assert_eq!(s.typed(), [B, UP]);
}

#[test]
fn reports_before_enumeration_are_dropped() {
    let mut s = Sim::new();
    s.bus_reset();
    s.end_session();
    for r in [A, UP, B, UP] {
        s.kb(r);
    }
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Idle);
    s.configure();
    s.polls(&IFACES, 5);
    assert_eq!(s.typed(), [UP]);
    assert_eq!(s.wire.len(), 4, "one all-released report per interface, two for consumer/system");
}

/// SET_CONFIGURATION(0) and a bus reset in the middle of a session: release,
/// fail what was pending, and start clean afterwards.
#[test]
fn bus_reset_releases_and_starts_clean() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    // The writer was waiting in a write when the endpoint went away.
    assert!(s.writing[0].is_some());
    s.bus_reset();
    assert_eq!(s.ack(), SyncPoll::Idle);
    s.kb(A);
    s.sync(2);
    assert_eq!(s.ack(), SyncPoll::Idle);

    s.configure();
    s.polls(&IFACES, 3);
    assert_eq!(s.typed(), [UP], "B went with the reset, A was never sent");
    s.kb(A);
    s.sync(3);
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(3));
}

/// The endpoint refuses a report before the release-all of the same bus
/// event is in (the order is the driver's business): still a loss.
#[test]
fn a_refused_report_is_a_lost_report() {
    let mut s = Sim::all();
    s.kb(B);
    s.kb(A);
    s.sync(1);
    let Some(Write::Report(_, token)) = s.writing[0].take() else { panic!("writer not waiting") };
    s.o.failed(Iface::Keyboard, token, s.now);
    assert_eq!(s.ack(), SyncPoll::Idle);
    s.sync(2);
    assert_eq!(s.ack(), SyncPoll::Idle);
}

/// A target that was away is not mistaken for one that ignores an
/// interface: after wake-up the stall time starts over.
#[test]
fn stall_time_starts_over_on_resume() {
    let mut s = Sim::all();
    s.suspend();
    s.wait(60_000);
    s.resume();
    // The endpoints still hold what they held before the suspend.
    s.mouse(mv(LEFT, 0));
    s.sync(1);
    assert_eq!(s.ack(), SyncPoll::Wait(s.now + STALL_MS));
    s.polls(&IFACES, 2);
    assert_eq!(s.ack(), SyncPoll::Ack(1));
}
