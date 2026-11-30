//! Review of f0323d0: acceptance checks for the mobile driver findings
//! (D1-mobile, M1, M2, M3-mobile). Each test asserts the CORRECT behaviour,
//! so it fails while the finding is real.
//!
//! Same approach as `loopback.rs` (the driver against the firmware's own
//! `DeviceEndpoint` on a simulated clock), plus a `writable` flag standing
//! in for CoreBluetooth's `canSendWriteWithoutResponse`.

use hidcast_core::driver::{Driver, DriverConfig, EndReason, Event, JobOutcome};
use hidcast_core::{HidKey, Layout};
use hidcast_proto::frame::MAX_FRAME_LEN;
use hidcast_proto::hid::{KeyboardReport, button, usage};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::msg::{DeviceMsg, HostMsg};
use hidcast_proto::session::DeviceEndpoint;

const ID: u64 = 0xC0FFEE;
const PSK: [u8; 32] = [0x42; 32];
const KEY_A: u8 = 0x04;
const KEY_B: u8 = 0x05;
const SHIFT: u8 = 0x02; // modifier bit of Left Shift

struct Receiver {
    dev: DeviceEndpoint,
    got: Vec<HostMsg>,
    /// Every frame the platform wrote, handshake included.
    frames: usize,
    nonce: u8,
}

impl Receiver {
    fn deliver(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        self.frames += 1;
        self.nonce = self.nonce.wrapping_add(1);
        let mut f = frame.to_vec();
        let mut out = [0u8; MAX_FRAME_LEN];
        let p = self.dev.on_frame(&mut f, &[self.nonce; 32], &mut out).expect("receiver accepts every frame");
        let mut replies = vec![];
        if p.reply_len > 0 {
            replies.push(out[..p.reply_len].to_vec());
        }
        if let Some(m) = p.msg {
            if let HostMsg::Sync(n) = &m {
                replies.push(self.dev.seal(&DeviceMsg::SyncAck(*n), &mut out).unwrap().to_vec());
            }
            self.got.push(m);
        }
        replies
    }

    fn keyboard(&self) -> Vec<KeyboardReport> {
        self.got.iter().filter_map(|m| if let HostMsg::Keyboard(r) = m { Some(*r) } else { None }).collect()
    }

    /// The button mask of every mouse report, in order.
    fn buttons(&self) -> Vec<u8> {
        self.got.iter().filter_map(|m| if let HostMsg::Mouse(r) = m { Some(r.buttons) } else { None }).collect()
    }
}

struct Sim {
    d: Driver,
    rx: Receiver,
    now: u64,
    connected: bool,
    /// `canSendWriteWithoutResponse`: false holds every write back.
    writable: bool,
    events: Vec<Event>,
}

impl Sim {
    fn new() -> Self {
        Self {
            d: Driver::new(DriverConfig::new(ID, PSK)),
            rx: Receiver { dev: DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK })), got: vec![], frames: 0, nonce: 0 },
            now: 1_000,
            connected: false,
            writable: true,
            events: vec![],
        }
    }

    /// The platform finished connecting and discovering services.
    fn connect(&mut self) {
        self.connected = true;
        self.rx.dev.reset();
        self.d.on_connected(self.now);
        self.run(20);
    }

    fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.step();
            self.now += 2;
        }
        self.step();
    }

    fn step(&mut self) {
        self.d.tick(self.now);
        while self.connected
            && self.writable
            && let Some(f) = self.d.next_frame(self.now)
        {
            for r in self.rx.deliver(&f) {
                self.d.on_notify(&r, self.now);
            }
        }
        while let Some(e) = self.d.poll_event() {
            if e == Event::CloseConnection && self.connected {
                self.connected = false;
                self.d.on_disconnected(self.now);
            }
            self.events.push(e);
        }
    }

    fn drop_link(&mut self) {
        self.connected = false;
        self.d.on_disconnected(self.now);
        self.step();
    }

    fn disconnected(&self) -> Vec<(EndReason, Option<u64>, bool)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                Event::Disconnected { reason, reconnect_in_ms, rescan } => Some((reason.clone(), *reconnect_in_ms, *rescan)),
                _ => None,
            })
            .collect()
    }
}

fn down(modifiers: u8, key: u8) -> KeyboardReport {
    KeyboardReport { modifiers, keys: [key, 0, 0, 0, 0, 0] }
}

fn tap(s: &mut Sim, key: u8) {
    s.d.key_down(HidKey::Keyboard(key));
    s.d.key_up(HidKey::Keyboard(key));
}

// ------------------------------------------------------------ D1 (mobile) ---

/// The review's acceptance check: hold back Bluetooth writes, submit a
/// complete tap, a click and two repeated taps, then drain. The target must
/// see every press and release exactly once, in order.
#[test]
fn d1_taps_and_a_click_survive_a_held_write_slot() {
    let mut s = Sim::new();
    s.connect();
    assert!(s.d.is_active());
    s.rx.got.clear();

    s.writable = false;
    tap(&mut s, KEY_A);
    s.d.mouse_button(button::LEFT, true);
    s.d.mouse_button(button::LEFT, false);
    tap(&mut s, KEY_B);
    tap(&mut s, KEY_B);
    s.run(20); // the stack is busy for 20 ms
    s.writable = true;
    s.run(300);

    let e = KeyboardReport::EMPTY;
    let want_keys = vec![down(0, KEY_A), e, down(0, KEY_B), e, down(0, KEY_B), e];
    let want_buttons = vec![button::LEFT, 0];
    assert_eq!(
        (s.rx.keyboard(), s.rx.buttons()),
        (want_keys, want_buttons),
        "(keyboard reports, mouse button masks): every press and release reaches the target once, in order"
    );
}

/// The touch-UI case: a soft key or trackpad tap produces down and up in the
/// same callback. No Bluetooth stall is involved at all; `next_frame` simply
/// isn't called in between.
#[test]
fn d1_tap_made_in_one_ui_callback_reaches_the_target() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();

    tap(&mut s, KEY_A);
    s.run(100);
    assert_eq!(s.rx.keyboard(), [down(0, KEY_A), KeyboardReport::EMPTY], "key tap");
}

/// "Tap = left click" on the trackpad, both edges from one gesture callback.
#[test]
fn d1_click_made_in_one_ui_callback_reaches_the_target() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();

    s.d.mouse_button(button::LEFT, true);
    s.d.mouse_button(button::LEFT, false);
    s.run(100);
    assert_eq!(s.rx.buttons(), [button::LEFT, 0], "trackpad tap (left click)");
}

/// Media keys go through `Desired::set_consumer`, which has the same shape.
#[test]
fn d1_consumer_key_tap_reaches_the_target() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    s.d.key_down(HidKey::Consumer(0x00E9)); // Volume Up
    s.d.key_up(HidKey::Consumer(0x00E9));
    s.run(100);
    let consumer: Vec<u16> =
        s.rx.got.iter().filter_map(|m| if let HostMsg::Consumer(u) = m { Some(*u) } else { None }).collect();
    assert_eq!(consumer, [0x00E9, 0]);
}

/// Control: with a timer period between down and up the same harness sees
/// both transitions (so the failures above aren't a harness artefact).
#[test]
fn d1_control_spaced_tap_is_delivered() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    s.d.key_down(HidKey::Keyboard(KEY_A));
    s.d.mouse_button(button::LEFT, true);
    s.run(20);
    s.d.key_up(HidKey::Keyboard(KEY_A));
    s.d.mouse_button(button::LEFT, false);
    s.run(20);
    assert_eq!(s.rx.keyboard(), [down(0, KEY_A), KeyboardReport::EMPTY]);
    assert_eq!(s.rx.buttons(), [button::LEFT, 0]);
}

// --------------------------------------------------------------------- M1 ---

/// Start typing "a" with writes delayed, press Shift before the next write
/// slot, keep holding it. Returns the sim after the job has finished.
fn m1_shift_pressed_while_a_stroke_is_pending() -> (Sim, u64) {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    s.events.clear();

    s.writable = false;
    let job = s.d.type_text("a", Layout::EnUs, None).unwrap();
    s.run(4); // the 10 ms timer ticks: the job stages its first report
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT)); // and stays held
    s.writable = true;
    s.run(500);
    (s, job)
}

/// A job that reports `Done` has typed its text.
#[test]
fn m1_job_reported_done_has_typed_its_character() {
    let (s, job) = m1_shift_pressed_while_a_stroke_is_pending();
    let done = s.events.contains(&Event::JobDone { job, outcome: JobOutcome::Done });
    let typed_a = s.rx.keyboard().iter().any(|r| r.keys.contains(&KEY_A));
    assert!(
        !done || typed_a,
        "the job reported Done but the receiver never saw 'a'; keyboard reports: {:?}",
        s.rx.keyboard()
    );
}

/// The user still holds Shift when the job ends, so the target must too.
#[test]
fn m1_modifier_pressed_during_a_job_is_still_held_afterwards() {
    let (s, _) = m1_shift_pressed_while_a_stroke_is_pending();
    assert!(!s.d.is_busy());
    assert_eq!(
        s.rx.keyboard().last(),
        Some(&down(SHIFT, 0)),
        "final keyboard state on the target; all reports: {:?}",
        s.rx.keyboard()
    );
}

/// No delayed writes at all: Shift is already down on the target when the
/// job starts and is never let go. The job must hand it back.
#[test]
fn m1_modifier_held_before_a_job_is_restored_after_it() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
    s.run(20);
    assert_eq!(s.rx.keyboard(), [down(SHIFT, 0)]);
    let job = s.d.type_text("a", Layout::EnUs, None).unwrap();
    s.run(500);
    assert!(s.events.contains(&Event::JobDone { job, outcome: JobOutcome::Done }));
    assert_eq!(
        s.rx.keyboard().last(),
        Some(&down(SHIFT, 0)),
        "Shift is still physically held; all reports: {:?}",
        s.rx.keyboard()
    );
}

/// No Bluetooth stall: the platform can always write and drains frames from
/// its 10 ms timer, as IOS_PLAN.md describes. A chord stages its next press
/// as soon as the previous `SyncAck` arrives (in `on_notify`), and that
/// report waits for the next timer tick. A key pressed in that gap replaces it.
#[test]
fn m1_chord_key_is_not_replaced_by_a_key_pressed_between_timer_ticks() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    s.events.clear();
    let job = s.d.send_chord(&[HidKey::Keyboard(usage::LEFT_CTRL), HidKey::Keyboard(usage::DELETE)]).unwrap();

    // Timer tick: Ctrl and its Sync are written; the ack is still in the air.
    s.d.tick(s.now);
    let mut acks = vec![];
    while let Some(f) = s.d.next_frame(s.now) {
        acks.extend(s.rx.deliver(&f));
    }
    assert_eq!(s.rx.keyboard(), [down(0x01, 0)]);
    assert_eq!(acks.len(), 1, "one SyncAck on its way back");

    // 4 ms later the ack arrives; 2 ms after that the user presses Shift.
    s.now += 4;
    s.d.on_notify(&acks[0], s.now);
    s.now += 2;
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
    s.d.key_up(HidKey::Keyboard(usage::LEFT_SHIFT));

    // The next timer ticks.
    s.now += 4;
    s.run(300);

    let done = s.events.contains(&Event::JobDone { job, outcome: JobOutcome::Done });
    let sent_delete = s.rx.keyboard().iter().any(|r| r.keys.contains(&usage::DELETE));
    assert!(
        !done || sent_delete,
        "the chord reported Done but Delete never reached the receiver; keyboard reports: {:?}",
        s.rx.keyboard()
    );
}

// --------------------------------------------------------------------- M2 ---

/// Cancel while the platform is still connecting / discovering services,
/// then let that discovery complete: no handshake, no session, no reconnect.
#[test]
fn m2_shutdown_while_discovery_is_pending_stays_shut_down() {
    let mut s = Sim::new();
    // The platform is connecting: the driver has heard nothing yet.
    s.d.shutdown();
    s.step();
    // The late didDiscoverCharacteristics / notify-ready callback.
    s.connect();
    s.run(100);

    let (frames, authenticated) = (s.rx.frames, s.events.contains(&Event::Active));
    // Whatever happens to the connection next, nothing is scheduled.
    if s.connected {
        s.drop_link();
    }
    let reconnects: Vec<_> = s.disconnected().into_iter().filter(|(_, wait, _)| wait.is_some()).collect();
    assert_eq!(
        (frames, authenticated, reconnects),
        (0, false, vec![]),
        "(frames written, session authenticated, reconnects scheduled) after shutdown"
    );
}

/// The same with a reconnect already pending: the link dropped, the driver
/// asked for a reconnect in 250 ms, the user disconnects during that wait.
#[test]
fn m2_shutdown_during_reconnect_backoff_stays_shut_down() {
    let mut s = Sim::new();
    s.connect();
    assert!(s.d.is_active());
    s.drop_link();
    assert_eq!(s.disconnected(), [(EndReason::LinkLost, Some(250), false)]);
    s.events.clear();
    s.rx.frames = 0;

    s.d.shutdown();
    s.step();
    // The attempt the platform had already started completes.
    s.now += 250;
    s.connect();
    s.run(100);

    assert_eq!(s.rx.frames, 0, "no Hello may be written after shutdown");
    assert!(!s.d.is_active(), "the session must not come back after shutdown");
}

// ------------------------------------------------------------ M3 (mobile) ---

/// A failed connect must ask for a rescan: the handle the platform tried
/// may be for an address the receiver no longer uses.
#[test]
fn m3_failed_connect_asks_for_a_rescan() {
    let mut s = Sim::new();
    s.d.on_connect_failed(s.now, "timed out");
    s.step();
    let d = s.disconnected();
    assert_eq!(d.len(), 1);
    assert!(matches!(d[0].0, EndReason::ConnectFailed(_)));
    assert_eq!(d[0].1, Some(250), "bounded backoff is kept");
    assert!(d[0].2, "rescan must be requested after a failed connect");
}

/// The whole scenario: an active session, the receiver restarts (new random
/// static address), the cached peripheral then times out again and again.
/// Somewhere along the way the driver has to ask for discovery.
#[test]
fn m3_receiver_with_a_new_address_is_rediscovered() {
    let mut s = Sim::new();
    s.connect();
    assert!(s.d.is_active());
    s.drop_link(); // the receiver rebooted
    for _ in 0..6 {
        // The platform retries what it was told to; the old handle times out.
        s.now += 5_000;
        s.d.on_connect_failed(s.now, "timed out");
        s.step();
    }
    let d = s.disconnected();
    assert_eq!(d.len(), 7);
    let waits: Vec<_> = d.iter().map(|(_, w, _)| w.unwrap()).collect();
    assert_eq!(waits, [250, 500, 1_000, 2_000, 4_000, 5_000, 5_000], "bounded backoff is kept");
    assert!(
        d.iter().any(|(_, _, rescan)| *rescan),
        "seven disconnects in a row and never a rescan request: {d:?}"
    );
}
