//! End-to-end tests of the link actor against the in-memory receiver.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::mock::MockReceiver;
use hidcast_link::{DisconnectReason, Layout, Link, LinkConfig, LinkError, LinkEvent, LinkHandle, MouseSource, TargetOs};
use hidcast_proto::hid::{KeyboardReport, MouseAccumulator, modifier, usage};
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

#[tokio::test(start_paused = true)]
async fn keyboard_latest_snapshot_wins() {
    let rx = MockReceiver::new(ID, PSK);
    rx.set_write_latency(Duration::from_millis(10));
    let (link, mut ev) = start(&rx, cfg(), None);
    active(&mut ev).await;
    rx.clear_log();
    for i in 0..50u8 {
        link.set_keyboard(kb(0, &[4 + (i % 20)]));
    }
    link.set_keyboard(kb(modifier::LEFT_SHIFT, &[0x1D]));
    sleep(Duration::from_millis(200)).await;
    let k = keyboards(&rx.received());
    assert_eq!(*k.last().unwrap(), kb(modifier::LEFT_SHIFT, &[0x1D]));
    assert!(k.len() <= 2, "burst was not coalesced: {} snapshots sent", k.len());
    assert!(link.stats().max_in_flight <= 2);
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
