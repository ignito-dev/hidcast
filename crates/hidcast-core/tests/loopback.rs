//! The driver against the firmware's own `DeviceEndpoint`, on a simulated
//! clock: handshake, heartbeats, pacing, jobs, failures and reconnect.

use hidcast_core::driver::{Driver, DriverConfig, EndReason, Event, JobOutcome};
use hidcast_core::{HidKey, Layout, RejectReason};
use hidcast_macros::MacroSet;
use hidcast_proto::frame::MAX_FRAME_LEN;
use hidcast_proto::hid::{KeyboardReport, MouseReport, usage};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::msg::{DeviceMsg, HostMsg};
use hidcast_proto::session::DeviceEndpoint;

const ID: u64 = 0xC0FFEE;
const PSK: [u8; 32] = [0x42; 32];

/// A receiver: the real device endpoint, acking every `Sync`.
struct Receiver {
    dev: DeviceEndpoint,
    got: Vec<HostMsg>,
    ack_syncs: bool,
    silent: bool,
    nonce: u8,
}

impl Receiver {
    fn new(key: KeyPage) -> Self {
        Self { dev: DeviceEndpoint::new(Some(key)), got: vec![], ack_syncs: true, silent: false, nonce: 0 }
    }

    fn deliver(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        if self.silent {
            return vec![];
        }
        self.nonce = self.nonce.wrapping_add(1);
        let mut f = frame.to_vec();
        let mut out = [0u8; MAX_FRAME_LEN];
        let p = self.dev.on_frame(&mut f, &[self.nonce; 32], &mut out).expect("receiver accepts every frame");
        let mut replies = vec![];
        if p.reply_len > 0 {
            replies.push(out[..p.reply_len].to_vec());
        }
        if p.became_active {
            replies.push(self.dev.seal(&DeviceMsg::Leds(2), &mut out).unwrap().to_vec());
        }
        if let Some(m) = p.msg {
            if let (HostMsg::Sync(n), true) = (&m, self.ack_syncs) {
                replies.push(self.dev.seal(&DeviceMsg::SyncAck(*n), &mut out).unwrap().to_vec());
            }
            self.got.push(m);
        }
        replies
    }

    /// Keyboard reports only (no heartbeats, syncs, mouse).
    fn keyboard(&self) -> Vec<KeyboardReport> {
        self.got.iter().filter_map(|m| if let HostMsg::Keyboard(r) = m { Some(*r) } else { None }).collect()
    }

    fn count(&self, f: impl Fn(&HostMsg) -> bool) -> usize {
        self.got.iter().filter(|m| f(m)).count()
    }
}

struct Sim {
    d: Driver,
    rx: Receiver,
    now: u64,
    connected: bool,
    events: Vec<Event>,
}

impl Sim {
    fn new() -> Self {
        Self::with(DriverConfig::new(ID, PSK), KeyPage { dev_id: ID, psk: PSK })
    }

    fn with(cfg: DriverConfig, key: KeyPage) -> Self {
        Self { d: Driver::new(cfg), rx: Receiver::new(key), now: 1_000, connected: false, events: vec![] }
    }

    fn connect(&mut self) {
        self.connected = true;
        self.rx.dev.reset();
        self.d.on_connected(self.now);
        self.run(20);
    }

    /// Advance `ms` in 2 ms steps, like a platform timer.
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

    /// Simulate the platform noticing a dropped connection.
    fn drop_link(&mut self) {
        self.connected = false;
        self.d.on_disconnected(self.now);
        self.step();
    }

    fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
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

#[test]
fn handshake_leds_and_heartbeats() {
    let mut s = Sim::new();
    s.connect();
    assert!(s.d.is_active());
    let ev = s.take_events();
    assert_eq!(ev[..2], [Event::Active, Event::Leds(2)]);
    s.rx.got.clear();
    s.run(1_000);
    let hb = s.rx.count(|m| *m == HostMsg::Heartbeat);
    assert!((19..=21).contains(&hb), "{hb} heartbeats in 1 s");
}

#[test]
fn interactive_keys_with_swap() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(usage::LEFT_GUI));
    s.d.key_down(HidKey::Keyboard(0x06)); // c
    s.run(20);
    s.d.set_swap_ctrl_gui(true);
    s.run(20);
    s.d.key_up(HidKey::Keyboard(0x06));
    s.d.key_up(HidKey::Keyboard(usage::LEFT_GUI));
    s.run(20);
    let kb = s.rx.keyboard();
    // ⌘ and C coalesce into one snapshot; the swap re-sends it as Ctrl+C.
    assert_eq!(kb, [down(0x08, 0x06), down(0x01, 0x06), KeyboardReport::EMPTY]);
}

#[test]
fn type_text_presses_and_releases_every_key() {
    let mut s = Sim::new();
    s.connect();
    s.take_events();
    let job = s.d.type_text("hI\n", Layout::EnUs, None).unwrap();
    s.run(500);
    let e = KeyboardReport::EMPTY;
    assert_eq!(s.rx.keyboard(), [down(0, 0x0B), e, down(0x02, 0x0C), e, down(0, 0x28), e]);
    assert_eq!(s.rx.count(|m| matches!(m, HostMsg::Sync(_))), 6, "every report acknowledged");
    let ev = s.take_events();
    let progress: Vec<_> = ev.iter().filter_map(|e| if let Event::JobProgress { done, total, .. } = e { Some((*done, *total)) } else { None }).collect();
    assert_eq!(progress, [(0, 3), (1, 3), (2, 3), (3, 3)]);
    assert!(ev.contains(&Event::JobDone { job, outcome: JobOutcome::Done }));
    assert!(!s.d.is_busy());
}

#[test]
fn unsupported_characters_queue_nothing() {
    let mut s = Sim::new();
    s.connect();
    assert!(s.d.type_text("price: 5€", Layout::EnUs, None).is_err());
    assert!(!s.d.is_busy());
}

#[test]
fn chord_presses_in_order_then_releases() {
    let mut s = Sim::new();
    s.connect();
    let keys = [HidKey::Keyboard(usage::LEFT_CTRL), HidKey::Keyboard(usage::LEFT_ALT), HidKey::Keyboard(usage::DELETE)];
    s.d.send_chord(&keys).unwrap();
    s.run(300);
    let kb = s.rx.keyboard();
    assert_eq!(kb, [down(0x01, 0), down(0x05, 0), down(0x05, usage::DELETE), KeyboardReport::EMPTY]);
}

/// Step the simulation until the receiver has seen `n` keyboard reports;
/// returns the time it took.
fn ms_until_keyboard_reports(s: &mut Sim, n: usize) -> u64 {
    let start = s.now;
    while s.rx.keyboard().len() < n && s.now < start + 2_000 {
        s.run(2);
    }
    s.now - start
}

#[test]
fn caps_lock_is_held_long_enough_for_macos() {
    // macOS ignores a Caps Lock tap shorter than about 80 ms.
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    s.d.send_chord(&[HidKey::Keyboard(0x39)]).unwrap();
    ms_until_keyboard_reports(&mut s, 1);
    let held = ms_until_keyboard_reports(&mut s, 2);
    assert_eq!(s.rx.keyboard(), [down(0, 0x39), KeyboardReport::EMPTY]);
    // Allow a simulation step or two (2 ms each) of measuring error.
    assert!(held + 4 >= hidcast_capture::CAPS_LOCK_MIN_HOLD_MS, "Caps Lock held only {held} ms");

    // Other chords keep the short hold.
    s.rx.got.clear();
    s.d.send_chord(&[HidKey::Keyboard(usage::DELETE)]).unwrap();
    ms_until_keyboard_reports(&mut s, 1);
    let held = ms_until_keyboard_reports(&mut s, 2);
    assert!(held < 100, "Delete held {held} ms");
}

#[test]
fn macro_with_press_type_release() {
    let set = MacroSet::from_toml(
        r#"
        [[macro]]
        name = "Shifted"
        steps = [{ press = "Shift" }, { chord = "A" }, { release = "Shift" }, { delay_ms = 50 }, { type = "ok" }]
        "#,
        "test",
    )
    .unwrap();
    let mut s = Sim::new();
    s.connect();
    s.take_events();
    let job = s.d.run_macro(&set.macros[0], Layout::EnUs, 0).unwrap();
    s.run(1_000);
    let e = KeyboardReport::EMPTY;
    assert_eq!(
        s.rx.keyboard(),
        [down(0x02, 0), down(0x02, 0x04), down(0x02, 0), e, down(0, 0x12), e, down(0, 0x0E), e]
    );
    let ev = s.take_events();
    assert!(ev.contains(&Event::JobProgress { job, done: 5, total: 5 }));
    assert!(ev.contains(&Event::JobDone { job, outcome: JobOutcome::Done }));
}

#[test]
fn mouse_motion_coalesces_and_is_paced() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    let start = s.now;
    // 200 touch events, one per 2 ms timer step: faster than the frame budget.
    for _ in 0..200 {
        s.d.mouse_move(3, -1);
        s.run(1);
    }
    s.run(50);
    let mouse: Vec<MouseReport> =
        s.rx.got.iter().filter_map(|m| if let HostMsg::Mouse(r) = m { Some(*r) } else { None }).collect();
    let (dx, dy) = mouse.iter().fold((0, 0), |(x, y), r| (x + r.dx as i32, y + r.dy as i32));
    assert_eq!((dx, dy), (600, -200), "no motion lost");
    let (frames, elapsed) = (s.rx.got.len() as u64, s.now - start);
    assert!(frames <= elapsed / 8 + 2, "{frames} frames in {elapsed} ms is over budget");
    assert!(mouse.len() >= 20, "only {} mouse frames", mouse.len());
}

#[test]
fn missing_sync_ack_fails_the_job_and_releases() {
    let mut s = Sim::new();
    s.connect();
    s.rx.ack_syncs = false;
    let job = s.d.type_text("abc", Layout::EnUs, None).unwrap();
    s.run(1_500);
    assert!(s.events.iter().any(|e| matches!(e, Event::JobDone { job: j, outcome: JobOutcome::Failed(_) } if *j == job)));
    assert_eq!(s.rx.got.iter().rev().find(|m| **m != HostMsg::Heartbeat), Some(&HostMsg::ReleaseAll));
}

#[test]
fn cancel_releases_everything() {
    let mut s = Sim::new();
    s.connect();
    let job = s.d.type_text(&"x".repeat(100), Layout::EnUs, None).unwrap();
    s.run(100);
    s.d.cancel(job);
    s.run(50);
    assert!(s.events.contains(&Event::JobDone { job, outcome: JobOutcome::Cancelled }));
    assert!(s.rx.got.contains(&HostMsg::ReleaseAll));
    let typed = s.rx.keyboard().len();
    s.run(500);
    assert_eq!(s.rx.keyboard().len(), typed, "nothing typed after cancel");
}

#[test]
fn silent_receiver_times_out_and_backs_off() {
    let mut s = Sim::new();
    s.rx.silent = true;
    for _ in 0..4 {
        s.connect();
        s.run(3_100);
    }
    let d = s.disconnected();
    assert_eq!(d.len(), 4);
    assert!(d.iter().all(|(r, _, rescan)| *r == EndReason::HandshakeTimeout && *rescan));
    let waits: Vec<_> = d.iter().map(|(_, w, _)| w.unwrap()).collect();
    assert_eq!(waits, [250, 500, 1_000, 2_000]);
}

#[test]
fn wrong_receiver_gives_up_after_three_rejects() {
    let mut s = Sim::with(DriverConfig::new(ID, PSK), KeyPage { dev_id: ID + 1, psk: PSK });
    for _ in 0..3 {
        s.connect();
        s.run(10);
    }
    let d = s.disconnected();
    assert!(d.iter().all(|(r, _, _)| *r == EndReason::Rejected(RejectReason::UnknownDevice)));
    assert_eq!(d.iter().map(|(_, w, _)| *w).collect::<Vec<_>>(), [Some(2_000), Some(2_000), None]);
}

#[test]
fn shutdown_releases_then_closes_without_reconnect() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(0x04));
    s.run(10);
    s.d.shutdown();
    s.run(20);
    assert_eq!(s.rx.got.last(), Some(&HostMsg::ReleaseAll));
    assert_eq!(s.disconnected(), [(EndReason::Closed, None, false)]);
}

#[test]
fn drop_mid_job_fails_it_and_reconnects_fast() {
    let mut s = Sim::new();
    s.connect();
    let job = s.d.type_text("hello", Layout::EnUs, None).unwrap();
    s.run(30);
    s.drop_link();
    assert!(s.events.iter().any(|e| matches!(e, Event::JobDone { job: j, outcome: JobOutcome::Failed(_) } if *j == job)));
    assert_eq!(s.disconnected(), [(EndReason::LinkLost, Some(250), false)]);
    // Reconnect: nothing the job held is re-asserted.
    s.rx.got.clear();
    s.connect();
    s.run(100);
    assert!(s.d.is_active());
    assert!(s.rx.keyboard().is_empty(), "{:?}", s.rx.keyboard());
}

#[test]
fn held_key_is_reasserted_after_reconnect() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
    s.run(10);
    s.drop_link();
    s.rx.got.clear();
    s.connect();
    assert_eq!(s.rx.keyboard(), [down(0x02, 0)]);
}

#[test]
fn identify_and_jobs_need_a_session() {
    let mut s = Sim::new();
    assert!(s.d.send_chord(&[HidKey::Keyboard(0x04)]).is_err());
    s.connect();
    s.d.identify();
    s.run(10);
    assert!(s.rx.got.contains(&HostMsg::Identify));
}
