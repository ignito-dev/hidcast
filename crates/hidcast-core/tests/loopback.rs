//! The driver against the firmware's own `DeviceEndpoint`, on a simulated
//! clock: handshake, heartbeats, pacing, jobs, failures and reconnect.

use hidcast_core::driver::{Driver, DriverConfig, EndReason, Event, JobOutcome};
use hidcast_core::{HidKey, Layout, RejectReason};
use hidcast_macros::MacroSet;
use hidcast_proto::frame::MAX_FRAME_LEN;
use hidcast_proto::hid::{KeyboardReport, MouseReport, button, usage};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::msg::{DeviceMsg, HostMsg};
use hidcast_proto::session::DeviceEndpoint;

const ID: u64 = 0xC0FFEE;
const PSK: [u8; 32] = [0x42; 32];

/// A receiver: the real device endpoint, acking every `Sync`.
struct Receiver {
    dev: DeviceEndpoint,
    got: Vec<HostMsg>,
    /// Every frame the platform wrote, handshake included.
    frames: usize,
    ack_syncs: bool,
    silent: bool,
    nonce: u8,
    /// `DeviceMsg::Features` bits announced when a session becomes active
    /// (`None`: firmware before 0.2.8, which announces nothing).
    features: Option<u8>,
}

impl Receiver {
    fn new(key: KeyPage) -> Self {
        Self { dev: DeviceEndpoint::new(Some(key)), got: vec![], frames: 0, ack_syncs: true, silent: false, nonce: 0, features: None }
    }

    fn deliver(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        self.frames += 1;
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
            if let Some(f) = self.features {
                replies.push(self.dev.seal(&DeviceMsg::Features(f), &mut out).unwrap().to_vec());
            }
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

    /// The receiver sends `msg` (a notification), as it does on its own.
    fn notify(&mut self, msg: DeviceMsg) {
        let mut out = [0u8; MAX_FRAME_LEN];
        let f = self.rx.dev.seal(&msg, &mut out).expect("active").to_vec();
        self.d.on_notify(&f, self.now);
        self.step();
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

/// "Controlling" is only for the receiver's light, and only firmware 0.2.8
/// and later can decode it: a receiver that announced no features is never
/// sent it. A newer one is told where it stands, at each change, and again
/// in the next session.
#[test]
fn controlling_is_only_sent_to_firmware_that_announced_it() {
    let told = |s: &Sim| -> Vec<bool> {
        s.rx.got.iter().filter_map(|m| if let HostMsg::Controlling(on) = m { Some(*on) } else { None }).collect()
    };
    let mut old = Sim::new();
    old.connect();
    old.d.set_controlling(true);
    old.run(200);
    assert!(old.rx.count(|m| *m == HostMsg::Heartbeat) > 0, "the driver is sending");
    assert_eq!(told(&old), Vec::<bool>::new(), "older firmware would end the session over it");

    let mut s = Sim::new();
    s.rx.features = Some(hidcast_proto::msg::feature::CONTROLLING);
    s.connect();
    s.run(100);
    assert_eq!(told(&s), [false], "told once where it stands");
    s.d.set_controlling(true);
    s.run(100);
    s.d.set_controlling(true);
    s.d.set_controlling(false);
    s.run(100);
    assert_eq!(told(&s), [false, true, false], "each change once");
    // A new session: the receiver starts out not controlled, and is told again.
    s.d.set_controlling(true);
    s.run(100);
    s.rx.got.clear();
    s.drop_link();
    s.connect();
    s.run(100);
    assert_eq!(told(&s), [true]);
}

/// `Wake` is only for firmware 0.2.9 and later, which says so with
/// `CanWake`: a receiver that never said it can wake the target is not sent
/// it, and neither is one that took it back, or the one of the next session.
#[test]
fn wake_is_only_sent_to_a_receiver_that_can() {
    let wakes = |s: &Sim| s.rx.count(|m| *m == HostMsg::Wake);
    let mut s = Sim::new();
    s.connect();
    s.take_events();
    s.d.wake();
    s.run(100);
    assert_eq!(wakes(&s), 0, "older firmware would end the session over it");
    assert!(!s.d.can_wake());

    s.notify(DeviceMsg::CanWake(true));
    assert!(s.take_events().contains(&Event::CanWake(true)));
    assert!(s.d.can_wake());
    s.d.wake();
    s.d.wake();
    s.run(100);
    assert_eq!(wakes(&s), 1, "once for the moment it was asked");

    s.notify(DeviceMsg::CanWake(false));
    s.d.wake();
    s.run(100);
    assert_eq!(wakes(&s), 1, "the target took its permission back");

    s.notify(DeviceMsg::CanWake(true));
    s.drop_link();
    s.d.wake();
    s.connect();
    s.d.wake();
    s.run(100);
    assert_eq!(wakes(&s), 1, "a new session starts without it");
    assert!(!s.d.can_wake());
}

#[test]
fn interactive_keys() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(usage::LEFT_GUI));
    s.d.key_down(HidKey::Keyboard(0x06)); // c
    s.run(20);
    s.d.key_up(HidKey::Keyboard(0x06));
    s.d.key_up(HidKey::Keyboard(usage::LEFT_GUI));
    s.run(20);
    // Every transition is its own snapshot, also the ones made between two
    // frames (⌘ then C; C up then ⌘ up). ⌘ is sent as it is.
    assert_eq!(s.rx.keyboard(), [down(0x08, 0), down(0x08, 0x06), down(0x08, 0), KeyboardReport::EMPTY]);
}

/// Only the keyboard and mouse reports, in the order the receiver got them.
fn keys_and_mouse(got: &[HostMsg]) -> Vec<HostMsg> {
    got.iter().filter(|m| matches!(m, HostMsg::Keyboard(_) | HostMsg::Mouse(_))).cloned().collect()
}

fn mouse(buttons: u8, dx: i16) -> HostMsg {
    HostMsg::Mouse(MouseReport { buttons, dx, ..Default::default() })
}

/// Keys and mouse buttons wait in different places (the transition queue,
/// the accumulator). Their order must survive the wait: a click and then a
/// key is not the same input as the key and then the click.
#[test]
fn clicks_and_keys_keep_their_order() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    let a = HidKey::Keyboard(0x04);
    let shift = HidKey::Keyboard(usage::LEFT_SHIFT);
    // All of it between two frames. Click into a field, type a letter.
    s.d.mouse_button(button::LEFT, true);
    s.d.mouse_button(button::LEFT, false);
    s.d.key_down(a);
    s.d.key_up(a);
    // Shift+click, Shift released right after the button.
    s.d.key_down(shift);
    s.d.mouse_move(7, 0);
    s.d.mouse_button(button::LEFT, true);
    s.d.mouse_button(button::LEFT, false);
    s.d.key_up(shift);
    // Motion afterwards has no place in the order and goes last.
    s.d.mouse_move(5, 0);
    s.d.mouse_button(button::RIGHT, true);
    s.run(200);
    let e = KeyboardReport::EMPTY;
    assert_eq!(
        keys_and_mouse(&s.rx.got),
        [
            mouse(button::LEFT, 0),
            mouse(0, 0),
            HostMsg::Keyboard(down(0, 0x04)),
            HostMsg::Keyboard(e),
            HostMsg::Keyboard(down(0x02, 0)),
            mouse(button::LEFT, 7),
            mouse(0, 0),
            HostMsg::Keyboard(e),
            mouse(button::RIGHT, 5),
        ]
    );
}

/// Motion alone never joins the queue: it adds up while keys go out.
#[test]
fn motion_is_not_queued_ahead_of_keys() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    for i in 0..10u8 {
        s.d.mouse_move(3, 0);
        s.d.key_down(HidKey::Keyboard(0x04 + i));
        s.d.key_up(HidKey::Keyboard(0x04 + i));
    }
    s.run(300);
    let got = keys_and_mouse(&s.rx.got);
    assert_eq!(got.len(), 21, "{got:?}");
    assert_eq!(got.last(), Some(&mouse(0, 30)), "one report for all the motion, after the keys");
}

/// The queue of unsent transitions is bounded: far more taps than it holds
/// lose transitions, but nothing stays held on the target.
#[test]
fn burst_beyond_the_queue_leaves_nothing_held() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    for i in 0..500u32 {
        let k = HidKey::Keyboard(0x04 + (i % 20) as u8);
        s.d.key_down(k);
        s.d.mouse_button(button::LEFT, true);
        s.d.key_down(HidKey::Consumer(0xE9));
        s.d.key_up(k);
        s.d.mouse_button(button::LEFT, false);
        s.d.key_up(HidKey::Consumer(0xE9));
    }
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
    s.run(2_000);
    let kb = s.rx.keyboard();
    assert!(kb.len() < 100, "{} keyboard reports: the queue is not bounded", kb.len());
    assert_eq!(kb.last(), Some(&down(0x02, 0)), "what is held last is what the target holds");
    let last = |f: fn(&HostMsg) -> bool| s.rx.got.iter().rev().find(|m| f(m)).cloned();
    assert_eq!(last(|m| matches!(m, HostMsg::Consumer(_))), Some(HostMsg::Consumer(0)));
    assert_eq!(last(|m| matches!(m, HostMsg::Mouse(_))), Some(mouse(0, 0)));
}

/// Taps and clicks made with no session are not replayed when one starts:
/// only what is held at that moment is asserted.
#[test]
fn input_while_disconnected_is_not_replayed() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(0x04));
    s.run(10);
    s.drop_link();
    s.rx.got.clear();

    s.d.key_up(HidKey::Keyboard(0x04));
    for u in [0x05, 0x06] {
        s.d.key_down(HidKey::Keyboard(u));
        s.d.key_up(HidKey::Keyboard(u));
    }
    s.d.key_down(HidKey::Consumer(0xE9));
    s.d.key_up(HidKey::Consumer(0xE9));
    s.d.mouse_button(button::LEFT, true);
    s.d.mouse_button(button::LEFT, false);
    s.d.mouse_button(button::RIGHT, true);
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));

    s.connect();
    s.run(100);
    let got: Vec<_> = s.rx.got.iter().filter(|m| **m != HostMsg::Heartbeat).cloned().collect();
    // Shift and the right button are held (in no particular order).
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.contains(&HostMsg::Keyboard(down(0x02, 0))) && got.contains(&mouse(button::RIGHT, 0)), "{got:?}");
}

/// A key pressed and released entirely while a job runs is not sent, and
/// neither is a media key; the job's own reports are untouched.
#[test]
fn input_made_entirely_during_a_job_is_not_sent() {
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    let job = s.d.type_text("ab", Layout::EnUs, None).unwrap();
    for _ in 0..10 {
        s.d.key_down(HidKey::Keyboard(0x1B));
        s.d.key_down(HidKey::Consumer(0xE9));
        s.run(2);
        s.d.key_up(HidKey::Keyboard(0x1B));
        s.d.key_up(HidKey::Consumer(0xE9));
        s.run(2);
    }
    assert!(s.d.is_busy(), "every tap was made while the job ran");
    s.run(500);
    assert!(s.events.contains(&Event::JobDone { job, outcome: JobOutcome::Done }));
    let e = KeyboardReport::EMPTY;
    assert_eq!(s.rx.keyboard(), [down(0, 0x04), e, down(0, 0x05), e]);
    assert_eq!(s.rx.count(|m| matches!(m, HostMsg::Consumer(_))), 0);
}

/// What the user holds comes back after a job whatever way it ends, and
/// only after the last of several jobs.
#[test]
fn held_keys_return_after_cancelled_failed_and_queued_jobs() {
    let shift = down(0x02, 0);
    let e = KeyboardReport::EMPTY;
    let relevant = |s: &Sim| -> Vec<HostMsg> {
        s.rx.got.iter().filter(|m| matches!(m, HostMsg::Keyboard(_) | HostMsg::Consumer(_) | HostMsg::ReleaseAll)).cloned().collect()
    };
    let held = |s: &mut Sim| {
        s.connect();
        s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
        s.d.key_down(HidKey::Consumer(0xE9));
        s.run(20);
        s.rx.got.clear();
    };

    // Cancelled while 'x' is down: everything is released, then Shift and
    // the media key are pressed again.
    let mut s = Sim::new();
    held(&mut s);
    let job = s.d.type_text("xxxx", Layout::EnUs, None).unwrap();
    s.run(6);
    s.d.cancel(job);
    s.run(100);
    assert_eq!(
        relevant(&s),
        [HostMsg::Keyboard(down(0, 0x1B)), HostMsg::ReleaseAll, HostMsg::Keyboard(shift), HostMsg::Consumer(0xE9)]
    );

    // Failed (no acknowledgement): the same.
    let mut s = Sim::new();
    held(&mut s);
    s.rx.ack_syncs = false;
    s.d.type_text("x", Layout::EnUs, None).unwrap();
    s.run(1_500);
    assert_eq!(
        relevant(&s),
        [HostMsg::Keyboard(down(0, 0x1B)), HostMsg::ReleaseAll, HostMsg::Keyboard(shift), HostMsg::Consumer(0xE9)]
    );

    // Two jobs in a row: Shift is not pressed in between.
    let mut s = Sim::new();
    held(&mut s);
    s.d.type_text("a", Layout::EnUs, None).unwrap();
    s.d.send_chord(&[HidKey::Keyboard(usage::LEFT_CTRL), HidKey::Consumer(0xCD)]).unwrap();
    s.run(500);
    assert!(!s.d.is_busy());
    assert_eq!(
        relevant(&s),
        [
            HostMsg::Keyboard(down(0, 0x04)),
            HostMsg::Keyboard(e),
            HostMsg::Keyboard(down(0x01, 0)),
            HostMsg::Consumer(0xCD),
            HostMsg::Keyboard(e),
            HostMsg::Consumer(0),
            HostMsg::Keyboard(shift),
            HostMsg::Consumer(0xE9),
        ]
    );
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

const CLOSED: Event = Event::Disconnected { reason: EndReason::Closed, reconnect_in_ms: None, rescan: false };

#[test]
fn shutdown_with_nothing_connected_cancels_the_attempt_and_reports_once() {
    let mut s = Sim::new();
    // The platform is scanning or connecting; the driver has no connection.
    s.d.shutdown();
    s.step();
    assert_eq!(s.take_events(), [Event::CloseConnection, CLOSED]);

    // Again (say, the app also goes to the background): nothing new.
    s.d.shutdown();
    s.step();
    assert_eq!(s.take_events(), []);

    // The attempt completes anyway: it is closed, without a second report.
    s.connect();
    assert_eq!(s.take_events(), [Event::CloseConnection]);
    assert_eq!((s.rx.frames, s.connected, s.d.is_active()), (0, false, false));

    // Or it fails, or the platform reports the cancelled attempt as ended.
    s.d.on_connect_failed(s.now, "cancelled");
    s.d.on_disconnected(s.now);
    s.step();
    assert_eq!(s.take_events(), []);
}

#[test]
fn start_after_shutdown_allows_a_session_again() {
    let mut s = Sim::new();
    s.connect();
    s.d.key_down(HidKey::Keyboard(usage::LEFT_SHIFT));
    s.run(10);
    s.d.shutdown();
    s.run(20);
    assert_eq!(s.disconnected(), [(EndReason::Closed, None, false)]);
    s.take_events();
    s.rx.got.clear();
    s.rx.frames = 0;

    // Without `start`, a connection is turned away.
    s.connect();
    assert_eq!((s.rx.frames, s.d.is_active()), (0, false));
    assert_eq!(s.take_events(), [Event::CloseConnection]);

    s.d.start();
    s.connect();
    assert!(s.d.is_active());
    assert!(s.take_events().contains(&Event::Active));
    // Shutdown forgot what was held, and its ReleaseAll isn't left over.
    assert!(s.rx.keyboard().is_empty(), "{:?}", s.rx.got);
    assert_eq!(s.rx.count(|m| *m == HostMsg::ReleaseAll), 0);

    // The new session reconnects like any other.
    s.drop_link();
    assert_eq!(s.disconnected(), [(EndReason::LinkLost, Some(250), false)]);
}

#[test]
fn start_begins_the_backoff_and_the_reject_count_afresh() {
    let mut s = Sim::with(DriverConfig::new(ID, PSK), KeyPage { dev_id: ID + 1, psk: PSK });
    for _ in 0..2 {
        s.connect();
        s.run(10);
    }
    for _ in 0..3 {
        s.d.on_connect_failed(s.now, "timed out");
    }
    s.step();
    assert_eq!(s.disconnected().last().unwrap().1, Some(4_000));
    s.d.shutdown();
    s.step();
    s.take_events();

    s.d.start();
    s.d.on_connect_failed(s.now, "timed out");
    s.step();
    assert_eq!(s.take_events(), [Event::Disconnected {
        reason: EndReason::ConnectFailed("timed out".into()),
        reconnect_in_ms: Some(250),
        rescan: true,
    }]);
    // Two rejections before the shutdown don't count towards giving up.
    for _ in 0..3 {
        s.connect();
        s.run(10);
    }
    assert_eq!(s.disconnected().iter().map(|(_, w, _)| *w).collect::<Vec<_>>(), [Some(2_000), Some(2_000), None]);
}

/// `start` is for ending a shutdown. A platform that calls it before every
/// attempt must not thereby undo the limit on rejections.
#[test]
fn start_without_a_shutdown_changes_nothing() {
    let mut s = Sim::with(DriverConfig::new(ID, PSK), KeyPage { dev_id: ID + 1, psk: PSK });
    for _ in 0..4 {
        s.d.start();
        s.connect();
        s.run(10);
    }
    assert_eq!(
        s.disconnected().iter().map(|(_, w, _)| *w).collect::<Vec<_>>(),
        [Some(2_000), Some(2_000), None, None]
    );
}

/// Disconnect and Connect tapped in quick succession, before the shutdown
/// has written its ReleaseAll: the session simply goes on.
#[test]
fn start_before_the_connection_was_closed_keeps_the_session() {
    let mut s = Sim::new();
    s.connect();
    s.take_events();
    s.rx.got.clear();
    s.d.shutdown();
    s.d.start();
    s.run(100);
    assert!(s.d.is_active());
    assert_eq!(s.rx.count(|m| *m == HostMsg::ReleaseAll), 1);
    assert_eq!(s.take_events(), []);
}

/// The user shuts down while the driver waits for the platform to close a
/// connection that failed its handshake: one report, and no reconnect.
#[test]
fn shutdown_while_a_failed_connection_is_closing_stops_the_retries() {
    let mut s = Sim::new();
    s.rx.silent = true;
    s.connected = true;
    s.d.on_connected(s.now);
    s.now += 3_100;
    s.d.tick(s.now); // handshake timeout: CloseConnection is queued
    s.d.shutdown();
    s.step();
    assert_eq!(s.take_events(), [Event::CloseConnection, Event::Disconnected {
        reason: EndReason::HandshakeTimeout,
        reconnect_in_ms: None,
        rescan: true,
    }]);
    s.d.on_disconnected(s.now);
    s.step();
    assert_eq!(s.take_events(), []);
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

/// The trackpad mapper feeding the driver, as the phone's trackpad view
/// does: a double tap and a double-tap drag reach the receiver as clicks
/// and a held button with motion, in order.
#[test]
fn trackpad_gestures_reach_the_target() {
    use hidcast_core::trackpad::{TouchPhase::*, Trackpad, TrackpadConfig};
    let mut s = Sim::new();
    s.connect();
    s.rx.got.clear();
    let mut pad = Trackpad::new(TrackpadConfig::default());
    let t0 = s.now;

    // Tap, tap.
    pad.touch(1, Began, 50.0, 50.0, t0);
    pad.touch(1, Ended, 50.0, 50.0, t0 + 40);
    pad.touch(2, Began, 50.0, 50.0, t0 + 120);
    pad.touch(2, Ended, 50.0, 50.0, t0 + 160);
    pad.apply(&mut s.d);
    s.run(200);
    let buttons = |got: &[HostMsg]| -> Vec<u8> {
        got.iter().filter_map(|m| if let HostMsg::Mouse(r) = m { Some(r.buttons) } else { None }).collect()
    };
    assert_eq!(buttons(&s.rx.got), [button::LEFT, 0, button::LEFT, 0], "double click");
    s.rx.got.clear();

    // Tap, then touch again and drag 40 points right (10 of them slop).
    let t = s.now;
    pad.touch(3, Began, 50.0, 50.0, t);
    pad.touch(3, Ended, 50.0, 50.0, t + 40);
    pad.touch(4, Began, 50.0, 50.0, t + 120);
    pad.apply(&mut s.d);
    s.run(30);
    for k in 1..=4 {
        pad.touch(4, Moved, 50.0 + 10.0 * k as f32 + 1.0, 50.0, s.now);
        pad.apply(&mut s.d);
        s.run(20);
    }
    pad.touch(4, Ended, 91.0, 50.0, s.now);
    pad.apply(&mut s.d);
    s.run(100);
    let got = keys_and_mouse(&s.rx.got);
    let dx: i32 = got.iter().map(|m| if let HostMsg::Mouse(r) = m { r.dx as i32 } else { 0 }).sum();
    assert_eq!(dx, 45, "30 points past the slop at 1.5 counts per point");
    assert!(
        got.iter().all(|m| matches!(m, HostMsg::Mouse(r) if r.dx == 0 || r.buttons == button::LEFT)),
        "every motion report has the button held: {got:?}"
    );
    assert_eq!(got.first().map(|m| buttons(std::slice::from_ref(m))), Some(vec![button::LEFT]));
    assert_eq!(buttons(&got).last(), Some(&0), "released at the end");
}
