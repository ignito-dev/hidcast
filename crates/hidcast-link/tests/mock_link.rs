//! End-to-end tests of the link actor against the in-memory receiver.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::mock::MockReceiver;
use hidcast_link::{DisconnectReason, Layout, Link, LinkConfig, LinkError, LinkEvent, LinkHandle, MouseSource, TargetOs};
use hidcast_proto::hid::{KeyboardReport, MouseAccumulator, MouseReport, button, modifier, usage};
use hidcast_proto::msg::{DeviceMsg, DeviceStatus, HostMsg, RejectReason};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, sleep, timeout};

const ID: u64 = 0x1122_3344_5566_7788;
const PSK: [u8; 32] = [0x42; 32];

type Events = UnboundedReceiver<LinkEvent>;

fn cfg() -> LinkConfig {
    LinkConfig::new(ID, PSK)
}

fn start(rx: &MockReceiver, cfg: LinkConfig, mouse: Option<Arc<dyn MouseSource>>) -> (LinkHandle, Events) {
    Link::spawn(rx.connector(), cfg, mouse)
}

/// Wait for the first event matching `pred`, returning everything seen.
async fn until(ev: &mut Events, pred: impl Fn(&LinkEvent) -> bool) -> Vec<LinkEvent> {
    let mut seen = Vec::new();
    loop {
        let e = timeout(Duration::from_secs(60), ev.recv()).await.expect("event timeout").expect("events closed");
        let hit = pred(&e);
        seen.push(e);
        if hit {
            return seen;
        }
    }
}

async fn active(ev: &mut Events) {
    until(ev, |e| *e == LinkEvent::Active).await;
}

fn kb(modifiers: u8, keys: &[u8]) -> KeyboardReport {
    let mut k = [0u8; 6];
    k[..keys.len()].copy_from_slice(keys);
    KeyboardReport { modifiers, keys: k }
}

fn keyboards(msgs: &[HostMsg]) -> Vec<KeyboardReport> {
    msgs.iter().filter_map(|m| if let HostMsg::Keyboard(k) = m { Some(*k) } else { None }).collect()
}

#[tokio::test(start_paused = true)]
async fn handshake_then_active() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Active).await;
    assert_eq!(seen[0], LinkEvent::Connecting { attempt: 1 });
    assert!(link.is_active());
    assert!(rx.is_active());
    assert_eq!((rx.hellos(), rx.sessions(), rx.bad_frames()), (1, 1, 0));
    link.wait_active(Duration::from_millis(1)).await.unwrap();
}

/// Every keyboard snapshot is a key going down or up: a burst the link can't
/// send as fast as it arrives is delivered whole and in order, not reduced to
/// its last snapshot.
#[tokio::test(start_paused = true)]
async fn keyboard_burst_is_sent_in_order() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_write_latency(Duration::from_millis(10));
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    let mut sent = Vec::new();
    for i in 0..25u8 {
        sent.extend([kb(0, &[4 + i]), KeyboardReport::EMPTY]);
    }
    sent.push(kb(modifier::LEFT_SHIFT, &[0x1D]));
    for r in &sent {
        link.set_keyboard(*r);
        // The same snapshot again changes nothing and is not sent twice.
        link.set_keyboard(*r);
    }
    sleep(Duration::from_secs(1)).await;
    assert_eq!(keyboards(&rx.received()), sent);
    assert!(link.stats().max_in_flight <= 2);
}

/// The queue of unsent transitions is bounded. A burst beyond it loses
/// transitions, but the target still ends up with the state held last (and
/// with nothing held once that is released).
#[tokio::test(start_paused = true)]
async fn burst_beyond_the_queue_ends_in_the_latest_state() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_write_latency(Duration::from_millis(10));
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    for i in 0..500u32 {
        link.set_keyboard(kb(0, &[4 + (i % 20) as u8]));
        link.set_consumer(0x00E9);
        link.set_keyboard(KeyboardReport::EMPTY);
        link.set_consumer(0);
    }
    link.set_keyboard(kb(modifier::LEFT_SHIFT, &[0x1D]));
    sleep(Duration::from_secs(2)).await;
    let msgs = rx.received();
    let k = keyboards(&msgs);
    assert_eq!(k.last(), Some(&kb(modifier::LEFT_SHIFT, &[0x1D])));
    assert!(k.len() < 100, "{} of 1001 snapshots sent: the queue is not bounded", k.len());
    let consumer = msgs.iter().rev().find(|m| matches!(m, HostMsg::Consumer(_)));
    assert_eq!(consumer, Some(&HostMsg::Consumer(0)), "the media key must not stay held");

    rx.clear_log();
    link.set_keyboard(KeyboardReport::EMPTY);
    sleep(Duration::from_millis(50)).await;
    assert_eq!(keyboards(&rx.received()), vec![KeyboardReport::EMPTY]);
}

/// Only the keyboard and mouse reports, in the order the receiver got them.
fn keys_and_mouse(msgs: &[HostMsg]) -> Vec<HostMsg> {
    msgs.iter().filter(|m| matches!(m, HostMsg::Keyboard(_) | HostMsg::Mouse(_))).cloned().collect()
}

fn mouse(buttons: u8, dx: i16) -> HostMsg {
    HostMsg::Mouse(MouseReport { buttons, dx, ..Default::default() })
}

/// A link with a mouse source and both write slots busy for 50 ms, so
/// whatever is submitted next has to wait together.
async fn stalled_link_with_mouse(rx: &MockReceiver) -> (LinkHandle, Arc<Mutex<MouseAccumulator>>, Events) {
    let acc = Arc::new(Mutex::new(MouseAccumulator::new()));
    let (link, mut ev) = start(rx, cfg(), Some(acc.clone() as Arc<dyn MouseSource>));
    active(&mut ev).await;
    rx.set_write_latency(Duration::from_millis(50));
    link.identify();
    link.set_system(0x82);
    sleep(Duration::from_millis(1)).await;
    assert_eq!(link.stats().max_in_flight, 2, "both write slots are taken");
    rx.clear_log();
    (link, acc, ev)
}

/// Keys and mouse buttons wait in different places (the link's queue, the
/// mouse source). Their order must survive the wait: a click and then a key
/// is not the same input as the key and then the click.
///
/// The events are 1 ms apart, far closer than the 50 ms a write slot takes,
/// so all of them wait together. (The source is shared state the link reads
/// when a key command reaches it, so events are told apart only as fast as
/// the actor handles commands: well under a millisecond, stalled or not.)
#[tokio::test(start_paused = true)]
async fn clicks_and_keys_keep_their_order_while_waiting() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, acc, _ev) = stalled_link_with_mouse(&rx).await;
    let step = || sleep(Duration::from_millis(1));
    let button = async |down: bool| {
        acc.lock().unwrap().set_button(button::LEFT, down);
        link.mouse_dirty();
        step().await;
    };
    let key = async |r: KeyboardReport| {
        link.set_keyboard(r);
        step().await;
    };
    let shift = kb(modifier::LEFT_SHIFT, &[]);

    // Click into a field, type a letter.
    button(true).await;
    button(false).await;
    key(kb(0, &[0x04])).await;
    key(KeyboardReport::EMPTY).await;
    // Shift+click, Shift released right after the button.
    key(shift).await;
    button(true).await;
    button(false).await;
    key(KeyboardReport::EMPTY).await;
    // A press that nothing follows stays in the source until there is room.
    button(true).await;

    sleep(Duration::from_secs(1)).await;
    assert_eq!(
        keys_and_mouse(&rx.received()),
        vec![
            mouse(button::LEFT, 0),
            mouse(0, 0),
            HostMsg::Keyboard(kb(0, &[0x04])),
            HostMsg::Keyboard(KeyboardReport::EMPTY),
            HostMsg::Keyboard(shift),
            mouse(button::LEFT, 0),
            mouse(0, 0),
            HostMsg::Keyboard(KeyboardReport::EMPTY),
            mouse(button::LEFT, 0),
        ]
    );
}

/// The source may already hold a button change when the link gets to a key
/// that was pressed before it (the source is updated directly, commands
/// travel through a channel). `mouse_dirty` is what places the change in
/// the command stream: it came after Shift here, so the click stays after.
#[tokio::test(start_paused = true)]
async fn button_changed_after_a_key_is_not_moved_ahead_of_it() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, acc, _ev) = stalled_link_with_mouse(&rx).await;
    let shift = kb(modifier::LEFT_SHIFT, &[]);
    // No pause anywhere: the link sees all of this at once.
    link.set_keyboard(shift);
    for down in [true, false] {
        acc.lock().unwrap().set_button(button::LEFT, down);
        link.mouse_dirty();
    }
    link.set_keyboard(KeyboardReport::EMPTY);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(
        keys_and_mouse(&rx.received()),
        vec![
            HostMsg::Keyboard(shift),
            mouse(button::LEFT, 0),
            mouse(0, 0),
            HostMsg::Keyboard(KeyboardReport::EMPTY),
        ]
    );
}

/// Motion has no place in the order of keys: it stays in the source and adds
/// up while keys go out, and a key never waits behind it.
#[tokio::test(start_paused = true)]
async fn waiting_motion_is_not_queued_ahead_of_keys() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, acc, _ev) = stalled_link_with_mouse(&rx).await;
    for i in 0..10u8 {
        acc.lock().unwrap().add_motion(3, 0);
        link.mouse_dirty();
        link.set_keyboard(kb(0, &[4 + i]));
    }
    sleep(Duration::from_secs(1)).await;
    let got = keys_and_mouse(&rx.received());
    assert_eq!(got.len(), 11, "{got:?}");
    assert_eq!(got.last(), Some(&mouse(0, 30)), "one report for all the motion, after the keys");
}

/// The same with the source the app uses, the capture router's mouse handle:
/// it tells the link whether a button changed or the pointer only moved.
#[tokio::test(start_paused = true)]
async fn motion_from_the_capture_router_is_not_queued_ahead_of_keys() {
    use hidcast_capture::{HotkeyConfig, OsKey, RawEvent, Router, RouterConfig};

    let (router, _out) = Router::new(RouterConfig {
        defer_grab_until_idle: false,
        hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
        ..Default::default()
    });
    // The router passes the mouse on only while it has the grab.
    let now = std::time::Instant::now();
    for down in [true, false] {
        for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
            router.handle_at(RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down, repeat: false }, now);
        }
    }
    assert!(router.is_grabbed());

    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), Some(Arc::new(router.mouse()) as Arc<dyn MouseSource>));
    active(&mut ev).await;
    rx.set_write_latency(Duration::from_millis(50));
    link.identify();
    link.set_system(0x82);
    sleep(Duration::from_millis(1)).await;
    assert_eq!(link.stats().max_in_flight, 2, "both write slots are taken");
    rx.clear_log();

    for i in 0..10u8 {
        router.handle_at(RawEvent::MouseMove { dx: 3, dy: 0 }, now);
        link.mouse_dirty();
        link.set_keyboard(kb(0, &[4 + i]));
    }
    // The link has seen the keys, with only motion in the source; none of
    // this could be sent yet.
    sleep(Duration::from_millis(1)).await;
    // A click is different: it goes ahead of the key pressed after it, and
    // takes the motion made so far along.
    router.handle_at(RawEvent::MouseButton { button: button::LEFT, down: true }, now);
    link.mouse_dirty();
    link.set_keyboard(KeyboardReport::EMPTY);

    sleep(Duration::from_secs(1)).await;
    let got = keys_and_mouse(&rx.received());
    assert_eq!(got.len(), 12, "{got:?}");
    assert_eq!(got[10..], [mouse(button::LEFT, 30), HostMsg::Keyboard(KeyboardReport::EMPTY)], "{got:?}");
}

/// Keys typed while there is no session are not typed later: only what is
/// held when the session starts is asserted.
#[tokio::test(start_paused = true)]
async fn keys_typed_while_disconnected_are_not_replayed() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    link.set_keyboard(kb(0, &[0x04]));
    sleep(Duration::from_millis(20)).await;
    rx.fail_next_connects(1);
    rx.drop_link();
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(DisconnectReason::ConnectFailed(_)))).await;
    rx.clear_log();

    // Released, a few taps, a media key tap, then Shift is held.
    link.set_keyboard(KeyboardReport::EMPTY);
    for u in [0x05, 0x06, 0x07] {
        link.set_keyboard(kb(0, &[u]));
        link.set_keyboard(KeyboardReport::EMPTY);
    }
    link.set_consumer(0x00E9);
    link.set_consumer(0);
    link.set_keyboard(kb(modifier::LEFT_SHIFT, &[]));

    active(&mut ev).await;
    sleep(Duration::from_millis(50)).await;
    let msgs = rx.received();
    assert_eq!(keyboards(&msgs), vec![kb(modifier::LEFT_SHIFT, &[])]);
    assert!(!msgs.iter().any(|m| matches!(m, HostMsg::Consumer(_))), "{msgs:?}");
}

#[tokio::test(start_paused = true)]
async fn mouse_coalescing_never_backlogs() {
    let rx = MockReceiver::new(ID, PSK);
    let latency = Duration::from_millis(8);
    rx.set_write_latency(latency);
    let acc = Arc::new(Mutex::new(MouseAccumulator::new()));
    let (link, mut ev) = start(&rx, cfg(), Some(acc.clone() as Arc<dyn MouseSource>));
    active(&mut ev).await;
    rx.clear_log();

    // 1 kHz mouse for 500 ms against a link that can do 125 writes/s.
    for _ in 0..500 {
        acc.lock().unwrap().add_motion(3, -1);
        link.mouse_dirty();
        sleep(Duration::from_millis(1)).await;
    }
    let stopped_at = Instant::now();
    sleep(Duration::from_millis(100)).await;

    let msgs = rx.received_timed();
    let mouse: Vec<_> = msgs
        .iter()
        .filter_map(|(t, m)| if let HostMsg::Mouse(r) = m { Some((*t, *r)) } else { None })
        .collect();
    let (dx, dy) = mouse.iter().fold((0i32, 0i32), |(x, y), (_, r)| (x + r.dx as i32, y + r.dy as i32));
    assert_eq!((dx, dy), (1500, -500), "motion must not be lost");
    assert!(mouse.len() <= 70, "{} mouse reports: not coalesced", mouse.len());
    assert!(mouse.len() >= 30, "{} mouse reports: link under-used", mouse.len());
    // No backlog: the last motion reached the receiver within ~2 writes.
    let last = mouse.last().unwrap().0;
    assert!(last.duration_since(stopped_at) <= latency * 3, "stale motion drained {:?} late", last - stopped_at);
    let s = link.stats();
    assert!(s.max_in_flight <= 2, "{s:?}");
}

#[tokio::test(start_paused = true)]
async fn heartbeat_when_idle() {
    let rx = MockReceiver::new(ID, PSK);
    let (_link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    let t0 = Instant::now();
    sleep(Duration::from_millis(1000)).await;
    let hb: Vec<Instant> =
        rx.received_timed().into_iter().filter(|(_, m)| *m == HostMsg::Heartbeat).map(|(t, _)| t).collect();
    assert!((19..=21).contains(&hb.len()), "{} heartbeats in 1 s", hb.len());
    let mut prev = t0;
    for t in hb {
        assert!(t - prev <= Duration::from_millis(51), "gap {:?}", t - prev);
        prev = t;
    }
}

#[tokio::test(start_paused = true)]
async fn no_heartbeat_while_busy() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    for i in 0..30u8 {
        link.set_keyboard(kb(0, &[4 + i % 2]));
        sleep(Duration::from_millis(20)).await;
    }
    let n = rx.received().iter().filter(|m| **m == HostMsg::Heartbeat).count();
    assert_eq!(n, 0);
}

#[tokio::test(start_paused = true)]
async fn reconnect_after_drop_reasserts_held_keys() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    link.set_keyboard(kb(0, &[usage::DELETE]));
    sleep(Duration::from_millis(20)).await;
    rx.drop_link();
    let seen = until(&mut ev, |e| *e == LinkEvent::Active).await;
    assert!(seen.iter().any(|e| matches!(e, LinkEvent::Disconnected(DisconnectReason::LinkLost))), "{seen:?}");
    assert!(seen.iter().any(|e| matches!(e, LinkEvent::Connecting { .. })));
    assert_eq!(rx.sessions(), 2);
    assert_eq!(rx.hellos(), 2);
    sleep(Duration::from_millis(20)).await;
    let msgs = rx.received();
    let last_kb = keyboards(&msgs).last().copied();
    assert_eq!(last_kb, Some(kb(0, &[usage::DELETE])));
    assert_eq!(keyboards(&msgs).len(), 2, "held state re-sent once after reconnect");
}

#[tokio::test(start_paused = true)]
async fn connect_failures_back_off_then_succeed() {
    let rx = MockReceiver::new(ID, PSK);
    rx.fail_next_connects(3);
    let t0 = Instant::now();
    let (_link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Active).await;
    let fails = seen.iter().filter(|e| matches!(e, LinkEvent::Disconnected(DisconnectReason::ConnectFailed(_)))).count();
    assert_eq!(fails, 3);
    assert!(seen.contains(&LinkEvent::Connecting { attempt: 4 }));
    // 250 + 500 + 1000 ms backoff.
    assert!(t0.elapsed() >= Duration::from_millis(1750), "{:?}", t0.elapsed());
}

#[tokio::test(start_paused = true)]
async fn wrong_key_never_activates() {
    let rx = MockReceiver::new(ID, [0x99; 32]);
    let mut c = cfg();
    c.reconnect = false;
    let (link, mut ev) = start(&rx, c, None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Stopped).await;
    assert!(!seen.contains(&LinkEvent::Active));
    assert!(seen.contains(&LinkEvent::Disconnected(DisconnectReason::HandshakeTimeout)), "{seen:?}");
    assert!(!rx.is_active());
    assert!(rx.bad_frames() >= 1, "device must have refused the Confirm");
    assert!(!link.is_active());
    assert!(matches!(link.send_chord(&[HidKey::Keyboard(4)]).await, Err(LinkError::NotActive)));
}

#[tokio::test(start_paused = true)]
async fn rate_limited_retries_after_backoff() {
    let rx = MockReceiver::new(ID, PSK);
    rx.reject_next_hellos(2, RejectReason::RateLimited);
    let t0 = Instant::now();
    let (_link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Active).await;
    let rejects = seen
        .iter()
        .filter(|e| **e == LinkEvent::Disconnected(DisconnectReason::Rejected(RejectReason::RateLimited)))
        .count();
    assert_eq!(rejects, 2);
    assert_eq!(rx.hellos(), 3);
    assert!(t0.elapsed() >= Duration::from_secs(4), "must honour the rate-limit backoff: {:?}", t0.elapsed());
}

#[tokio::test(start_paused = true)]
async fn fatal_reject_stops() {
    let rx = MockReceiver::new(ID + 1, PSK); // holds a different dev_id
    let (_link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Stopped).await;
    let rejects = seen
        .iter()
        .filter(|e| **e == LinkEvent::Disconnected(DisconnectReason::Rejected(RejectReason::UnknownDevice)))
        .count();
    assert_eq!(rejects, 3, "gives up after 3 consecutive rejections: {seen:?}");
    assert_eq!(seen.iter().filter(|e| matches!(e, LinkEvent::Error(_))).count(), 3, "each one surfaced");
    assert_eq!(rx.session_failures(), 3, "cached peripheral dropped after each");
    sleep(Duration::from_secs(10)).await;
    assert_eq!(rx.hellos(), 3, "no retries after giving up");

    let rx = MockReceiver::unprovisioned();
    let (_link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Stopped).await;
    assert!(seen.contains(&LinkEvent::Disconnected(DisconnectReason::Rejected(RejectReason::NotProvisioned))));
}

#[tokio::test(start_paused = true)]
async fn type_text_order_and_repeats() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_write_latency(Duration::from_millis(5));
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    link.type_text("aaB\n", Layout::EnUs).await.unwrap();
    let e = KeyboardReport::EMPTY;
    let a = kb(0, &[0x04]);
    let b = kb(modifier::LEFT_SHIFT, &[0x05]);
    let enter = kb(0, &[0x28]);
    let msgs = rx.received();
    assert_eq!(keyboards(&msgs), vec![a, e, a, e, b, e, enter, e]);
    // Every snapshot was followed by a Sync before the next one.
    let seq: Vec<char> = msgs
        .iter()
        .filter_map(|m| match m {
            HostMsg::Keyboard(_) => Some('K'),
            HostMsg::Sync(_) => Some('S'),
            _ => None,
        })
        .collect();
    assert_eq!(seq.iter().collect::<String>(), "KS".repeat(8));
}

#[tokio::test(start_paused = true)]
async fn type_text_refuses_unknown_chars_before_typing() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    let err = link.type_text("abc€", Layout::EnUs).await.unwrap_err();
    assert!(matches!(err, LinkError::Layout(_)), "{err}");
    assert!(keyboards(&rx.received()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn chord_press_hold_release() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_write_latency(Duration::from_millis(5));
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    let keys = hidcast_capture::parse_chord("Ctrl+Alt+Del").unwrap();
    link.send_chord(&keys).await.unwrap();
    let timed = rx.received_timed();
    let k: Vec<_> =
        timed.iter().filter_map(|(t, m)| if let HostMsg::Keyboard(k) = m { Some((*t, *k)) } else { None }).collect();
    let ca = modifier::LEFT_CTRL | modifier::LEFT_ALT;
    assert_eq!(
        k.iter().map(|x| x.1).collect::<Vec<_>>(),
        vec![kb(modifier::LEFT_CTRL, &[]), kb(ca, &[]), kb(ca, &[usage::DELETE]), KeyboardReport::EMPTY]
    );
    assert!(k[3].0 - k[2].0 >= Duration::from_millis(30), "held {:?}", k[3].0 - k[2].0);

    // Consumer keys use their own interface and are released too.
    rx.clear_log();
    link.send_chord(&[HidKey::Consumer(0xE9)]).await.unwrap();
    let c: Vec<_> = rx.received().into_iter().filter(|m| matches!(m, HostMsg::Consumer(_))).collect();
    assert_eq!(c, vec![HostMsg::Consumer(0xE9), HostMsg::Consumer(0)]);
}

/// Keyboard, consumer and system reports and `ReleaseAll`, in order.
fn key_reports(msgs: &[HostMsg]) -> Vec<HostMsg> {
    let keep = |m: &&HostMsg| {
        matches!(m, HostMsg::Keyboard(_) | HostMsg::Consumer(_) | HostMsg::System(_) | HostMsg::ReleaseAll)
    };
    msgs.iter().filter(keep).cloned().collect()
}

/// A job of several steps ([`LinkHandle::begin_job`], what a macro runs as):
/// between its steps, too, the reports are the job's. Live input is not
/// sent, other jobs wait, and a finished job hands over to what the user
/// holds at that moment.
#[tokio::test(start_paused = true)]
async fn job_owns_the_reports_from_begin_to_finish() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    let (shift, ctrl) = (kb(modifier::LEFT_SHIFT, &[]), kb(modifier::LEFT_CTRL, &[]));
    link.set_keyboard(shift);
    sleep(Duration::from_millis(20)).await;
    rx.clear_log();

    let job = link.begin_job().await.unwrap();
    job.set_keyboard(ctrl);
    job.sync().await.unwrap();
    // The user taps X with Shift still down, and holds a media key.
    link.set_keyboard(kb(modifier::LEFT_SHIFT, &[0x1B]));
    link.set_keyboard(shift);
    link.set_consumer(0x00CD);
    sleep(Duration::from_millis(50)).await;
    job.type_text("a", Layout::EnUs).await.unwrap();
    job.set_system(0x82);
    job.sync().await.unwrap();

    let chord = tokio::spawn({
        let link = link.clone();
        async move { link.send_chord(&[HidKey::Keyboard(0x2B)]).await }
    });
    sleep(Duration::from_millis(200)).await;
    assert!(!chord.is_finished(), "one job at a time");
    job.finish();
    chord.await.unwrap().unwrap();
    sleep(Duration::from_millis(20)).await;

    assert_eq!(
        key_reports(&rx.received()),
        vec![
            HostMsg::Keyboard(ctrl),
            HostMsg::Keyboard(kb(0, &[0x04])),
            HostMsg::Keyboard(KeyboardReport::EMPTY),
            HostMsg::System(0x82),
            // Finished: the live state replaces what the job left.
            HostMsg::Keyboard(shift),
            HostMsg::Consumer(0x00CD),
            HostMsg::System(0),
            // The chord that waited, and the live keyboard after it.
            HostMsg::Keyboard(kb(0, &[0x2B])),
            HostMsg::Keyboard(KeyboardReport::EMPTY),
            HostMsg::Keyboard(shift),
        ]
    );
}

/// A job that is dropped without `finish` may have keys down: the target
/// releases everything, then gets what the user holds.
#[tokio::test(start_paused = true)]
async fn unfinished_job_releases_everything_then_restores_live_state() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    let (shift, ctrl) = (kb(modifier::LEFT_SHIFT, &[]), kb(modifier::LEFT_CTRL, &[]));
    link.set_keyboard(shift);
    sleep(Duration::from_millis(20)).await;
    rx.clear_log();

    let job = link.begin_job().await.unwrap();
    job.set_keyboard(ctrl);
    job.set_consumer(0x00E9);
    job.sync().await.unwrap();
    drop(job);
    link.sync().await.unwrap();
    assert_eq!(
        key_reports(&rx.received()),
        vec![HostMsg::Keyboard(ctrl), HostMsg::Consumer(0x00E9), HostMsg::ReleaseAll, HostMsg::Keyboard(shift)]
    );
}

#[tokio::test(start_paused = true)]
async fn job_needs_an_active_link() {
    let rx = MockReceiver::new(ID, PSK);
    rx.fail_next_connects(1000);
    let (link, _ev) = start(&rx, cfg(), None);
    assert!(matches!(link.begin_job().await, Err(LinkError::NotActive)));
}

#[tokio::test(start_paused = true)]
async fn sync_without_ack_times_out() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_auto_sync_ack(false);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    assert!(matches!(link.sync().await, Err(LinkError::Timeout(_))));
    // A failed chord releases everything.
    rx.clear_log();
    assert!(link.send_chord(&[HidKey::Keyboard(usage::LEFT_GUI), HidKey::Keyboard(0x0F)]).await.is_err());
    sleep(Duration::from_millis(10)).await;
    assert!(rx.received().contains(&HostMsg::ReleaseAll));
}

#[tokio::test(start_paused = true)]
async fn device_messages_become_events() {
    let rx = MockReceiver::new(ID, PSK);
    let (_link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    assert!(rx.notify(&DeviceMsg::Leds(0b11)));
    until(&mut ev, |e| *e == LinkEvent::Leds(0b11)).await;
    let st = DeviceStatus { usb_configured: true, boot_protocol: true, usb_suspended: false };
    assert!(rx.notify(&DeviceMsg::Status(st)));
    until(&mut ev, |e| *e == LinkEvent::Status(st)).await;
    assert!(rx.notify(&DeviceMsg::LinkQuality { rssi: -58 }));
    until(&mut ev, |e| *e == LinkEvent::LinkQuality(-58)).await;
}

#[tokio::test(start_paused = true)]
async fn target_os_reported_on_activation_and_change() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_target_os(Some(TargetOs::MacOs));
    let (_link, mut ev) = start(&rx, cfg(), None);
    // Right after Active, before anything else the receiver sends.
    let seen = until(&mut ev, |e| *e == LinkEvent::TargetOs(TargetOs::MacOs)).await;
    let i = seen.iter().position(|e| *e == LinkEvent::Active).expect("active first");
    assert_eq!(i + 2, seen.len(), "{seen:?}");
    // Re-enumeration (e.g. reboot into the BIOS) while connected.
    rx.set_target_os(Some(TargetOs::Bios));
    until(&mut ev, |e| *e == LinkEvent::TargetOs(TargetOs::Bios)).await;
    // A new session gets the current value again.
    rx.drop_link();
    let seen = until(&mut ev, |e| matches!(e, LinkEvent::TargetOs(_))).await;
    assert!(seen.contains(&LinkEvent::Active));
    assert_eq!(seen.last(), Some(&LinkEvent::TargetOs(TargetOs::Bios)));
    // Over the raw message too.
    assert!(rx.notify(&DeviceMsg::TargetOs(TargetOs::Unknown)));
    until(&mut ev, |e| *e == LinkEvent::TargetOs(TargetOs::Unknown)).await;
}

#[tokio::test(start_paused = true)]
async fn older_firmware_sends_no_target_os() {
    let rx = MockReceiver::new(ID, PSK);
    let (_link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    assert!(rx.notify(&DeviceMsg::Leds(1)));
    let seen = until(&mut ev, |e| *e == LinkEvent::Leds(1)).await;
    assert!(!seen.iter().any(|e| matches!(e, LinkEvent::TargetOs(_))), "{seen:?}");
}

#[tokio::test(start_paused = true)]
async fn release_all_preempts_and_shutdown_is_clean() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    link.set_keyboard(kb(0, &[4]));
    link.release_all();
    sleep(Duration::from_millis(5)).await;
    assert_eq!(rx.received().first(), Some(&HostMsg::ReleaseAll));
    assert!(keyboards(&rx.received()).is_empty(), "stale snapshot must not follow ReleaseAll");

    rx.clear_log();
    link.shutdown().await;
    assert_eq!(rx.received().last(), Some(&HostMsg::ReleaseAll));
    assert!(!rx.is_connected());
    let seen = until(&mut ev, |e| *e == LinkEvent::Stopped).await;
    assert!(seen.contains(&LinkEvent::Disconnected(DisconnectReason::Shutdown)));
}

#[tokio::test(start_paused = true)]
async fn shutdown_while_connecting() {
    let rx = MockReceiver::new(ID, PSK);
    rx.fail_next_connects(1000);
    let (link, mut ev) = start(&rx, cfg(), None);
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(_))).await;
    link.shutdown().await;
    until(&mut ev, |e| *e == LinkEvent::Stopped).await;
}

#[tokio::test(start_paused = true)]
async fn mouse_motion_while_down_is_discarded() {
    let rx = MockReceiver::new(ID, PSK);
    rx.fail_next_connects(1);
    let acc = Arc::new(Mutex::new(MouseAccumulator::new()));
    let (link, mut ev) = start(&rx, cfg(), Some(acc.clone() as Arc<dyn MouseSource>));
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(_))).await;
    acc.lock().unwrap().add_motion(500, 0);
    link.mouse_dirty();
    active(&mut ev).await;
    sleep(Duration::from_millis(20)).await;
    assert!(!rx.received().iter().any(|m| matches!(m, HostMsg::Mouse(_))), "stale motion replayed");
}

#[tokio::test(start_paused = true)]
async fn single_forged_fatal_reject_is_retried() {
    // An impostor (or a forged plaintext frame) says "unknown device" once:
    // the link must not give up on the real receiver.
    let rx = MockReceiver::new(ID, PSK);
    rx.reject_next_hellos(2, RejectReason::UnknownDevice);
    let t0 = Instant::now();
    let (_link, mut ev) = start(&rx, cfg(), None);
    let seen = until(&mut ev, |e| *e == LinkEvent::Active).await;
    assert_eq!(
        seen.iter()
            .filter(|e| **e == LinkEvent::Disconnected(DisconnectReason::Rejected(RejectReason::UnknownDevice)))
            .count(),
        2
    );
    assert!(!seen.contains(&LinkEvent::Stopped));
    assert_eq!(rx.session_failures(), 2);
    assert!(t0.elapsed() >= Duration::from_secs(4), "backs off between rejects: {:?}", t0.elapsed());
}

#[tokio::test(start_paused = true)]
async fn forged_reject_in_active_session_is_ignored() {
    use hidcast_proto::frame::encode_handshake;
    use hidcast_proto::msg::HandshakeD2H;
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    let mut buf = [0u8; 64];
    let f = encode_handshake(&HandshakeD2H::Reject(RejectReason::UnknownDevice), &mut buf).unwrap().to_vec();
    assert!(rx.inject_raw(&f));
    sleep(Duration::from_millis(200)).await;
    assert!(link.is_active());
    link.sync().await.expect("session still works");
    assert_eq!(rx.sessions(), 1);
}

/// `Wake` is only sent to a receiver that announced `CanWake(true)` in the
/// current session: not before `CanWake(true)`, not after `CanWake(false)`,
/// and not after a reconnect until announced again.
#[tokio::test(start_paused = true)]
async fn wake_is_only_sent_to_a_receiver_that_can() {
    let wakes = |rx: &MockReceiver| rx.received().iter().filter(|m| **m == HostMsg::Wake).count();
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    link.wake();
    link.identify();
    sleep(Duration::from_millis(100)).await;
    assert!(rx.received().contains(&HostMsg::Identify), "the link is sending");
    assert_eq!(wakes(&rx), 0, "older firmware would end the session over it");

    assert!(rx.notify(&DeviceMsg::CanWake(true)));
    until(&mut ev, |e| *e == LinkEvent::CanWake(true)).await;
    link.wake();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(wakes(&rx), 1);

    assert!(rx.notify(&DeviceMsg::CanWake(false)));
    until(&mut ev, |e| *e == LinkEvent::CanWake(false)).await;
    link.wake();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(wakes(&rx), 1, "the target took its permission back");

    // A new session starts without it.
    assert!(rx.notify(&DeviceMsg::CanWake(true)));
    until(&mut ev, |e| *e == LinkEvent::CanWake(true)).await;
    rx.drop_link();
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(_))).await;
    active(&mut ev).await;
    rx.clear_log();
    link.wake();
    link.identify();
    sleep(Duration::from_millis(100)).await;
    assert!(rx.received().contains(&HostMsg::Identify));
    assert_eq!(wakes(&rx), 0);
    link.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn enter_bootloader_is_acked() {
    let rx = MockReceiver::new(ID, PSK);
    let mut c = cfg();
    c.reconnect = false;
    let (link, mut ev) = start(&rx, c, None);
    assert!(matches!(link.enter_bootloader().await, Err(LinkError::NotActive)));
    active(&mut ev).await;
    link.enter_bootloader().await.expect("acknowledged");
    assert_eq!(rx.bootloader_requests(), 1);
    assert!(rx.received().contains(&HostMsg::EnterBootloader));
    // The receiver resets: the link drops.
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(_))).await;
    link.shutdown().await;
}

/// `Controlling` is only sent to receivers that announce
/// `feature::CONTROLLING`: a receiver that announces no features never
/// receives it, while one that does is told the current state on connect,
/// at each change, and again on reconnect.
#[tokio::test(start_paused = true)]
async fn controlling_is_only_sent_to_firmware_that_announced_it() {
    let told = |rx: &MockReceiver| -> Vec<bool> {
        rx.received().iter().filter_map(|m| if let HostMsg::Controlling(on) = m { Some(*on) } else { None }).collect()
    };
    // Receiver that announces no features.
    let old = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&old, cfg(), None);
    active(&mut ev).await;
    link.set_controlling(true);
    link.identify();
    sleep(Duration::from_millis(100)).await;
    assert!(old.received().contains(&HostMsg::Identify), "the link is sending");
    assert_eq!(told(&old), Vec::<bool>::new(), "older firmware would end the session over it");
    link.shutdown().await;

    // Receiver that announces CONTROLLING.
    let new = MockReceiver::new(ID, PSK);
    new.set_features(Some(hidcast_proto::msg::feature::CONTROLLING));
    let (link, mut ev) = start(&new, cfg(), None);
    active(&mut ev).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(told(&new), [false], "told once where it stands");
    link.set_controlling(true);
    sleep(Duration::from_millis(100)).await;
    link.set_controlling(true);
    link.set_controlling(false);
    sleep(Duration::from_millis(100)).await;
    assert_eq!(told(&new), [false, true, false], "each change once");
    // A new session: the receiver starts out not controlled, and is told again.
    link.set_controlling(true);
    sleep(Duration::from_millis(100)).await;
    new.clear_log();
    new.drop_link();
    until(&mut ev, |e| matches!(e, LinkEvent::Disconnected(_))).await;
    active(&mut ev).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(told(&new), [true]);
    link.shutdown().await;
}
