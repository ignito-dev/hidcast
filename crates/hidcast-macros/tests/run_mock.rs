//! `run` against the link's in-memory receiver, with paused tokio time.

use std::time::Duration;

use hidcast_link::mock::MockReceiver;
use hidcast_link::{Link, LinkConfig, LinkEvent, LinkHandle};
use hidcast_macros::{CancellationToken, Layout, Macro, MacroError, MacroSet, Step, chord_keys, run};
use hidcast_proto::hid::{KeyboardReport, modifier};
use hidcast_proto::msg::HostMsg;
use tokio::time::{Instant, sleep, timeout};

const ID: u64 = 0x0102_0304_0506_0708;
const PSK: [u8; 32] = [7; 32];
const TAB: u8 = 0x2B;

async fn start() -> (MockReceiver, LinkHandle) {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = Link::spawn(rx.connector(), LinkConfig::new(ID, PSK), None);
    loop {
        let e = timeout(Duration::from_secs(30), ev.recv()).await.unwrap().unwrap();
        if e == LinkEvent::Active {
            break;
        }
    }
    tokio::spawn(async move { while ev.recv().await.is_some() {} });
    rx.clear_log();
    (rx, link)
}

fn mac(steps: Vec<Step>) -> Macro {
    Macro { name: "test".into(), slot: None, steps, targets: None, confirm: false, os: None }
}

fn chord(s: &str) -> Step {
    Step::Chord(chord_keys(s).unwrap())
}

fn kb(modifiers: u8, keys: &[u8]) -> KeyboardReport {
    let mut k = [0u8; 6];
    k[..keys.len()].copy_from_slice(keys);
    KeyboardReport { modifiers, keys: k }
}

/// Input-carrying messages only (no heartbeats / syncs).
fn input(rx: &MockReceiver) -> Vec<(Instant, HostMsg)> {
    rx.received_timed()
        .into_iter()
        .filter(|(_, m)| !matches!(m, HostMsg::Heartbeat | HostMsg::Sync(_) | HostMsg::Confirm))
        .collect()
}

fn keyboards(rx: &MockReceiver) -> Vec<KeyboardReport> {
    input(rx).into_iter().filter_map(|(_, m)| if let HostMsg::Keyboard(k) = m { Some(k) } else { None }).collect()
}

#[tokio::test(start_paused = true)]
async fn steps_in_order_with_delays() {
    let (rx, link) = start().await;
    let m = mac(vec![chord("Ctrl+Alt+Del"), Step::Delay(Duration::from_millis(800)), Step::Type("ab".into()), chord("Tab")]);
    let mut prog = Vec::new();
    let t0 = Instant::now();
    run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |d, t| prog.push((d, t))).await.unwrap();
    assert_eq!(prog, vec![(0, 4), (1, 4), (2, 4), (3, 4), (4, 4)]);
    let (c, a, del) = (modifier::LEFT_CTRL, modifier::LEFT_ALT, 0x4C);
    assert_eq!(
        keyboards(&rx),
        vec![
            kb(c, &[]),
            kb(c | a, &[]),
            kb(c | a, &[del]),
            kb(0, &[]),
            kb(0, &[0x04]),
            kb(0, &[]),
            kb(0, &[0x05]),
            kb(0, &[]),
            kb(0, &[TAB]),
            kb(0, &[]),
        ]
    );
    // The 800 ms delay sits between the chord's release and the first letter.
    let msgs = input(&rx);
    let chord_up = msgs[3].0;
    let a_down = msgs[4].0;
    assert!(a_down - chord_up >= Duration::from_millis(800), "{:?}", a_down - chord_up);
    assert!(a_down - chord_up < Duration::from_millis(900), "{:?}", a_down - chord_up);
    assert!(Instant::now() - t0 >= Duration::from_millis(800));
    assert!(!msgs.iter().any(|(_, m)| *m == HostMsg::ReleaseAll));
}

#[tokio::test(start_paused = true)]
async fn key_delay_spaces_steps() {
    let (rx, link) = start().await;
    let m = mac(vec![chord("A"), chord("B")]);
    run(&link, &m, Layout::EnUs, Duration::from_millis(250), &CancellationToken::new(), |_, _| {}).await.unwrap();
    let msgs = input(&rx);
    assert_eq!(msgs.len(), 4);
    let gap = msgs[2].0 - msgs[1].0;
    assert!(gap >= Duration::from_millis(250) && gap < Duration::from_millis(300), "{gap:?}");
}

#[tokio::test(start_paused = true)]
async fn uses_target_layout() {
    for (layout, expect) in [(Layout::EnUs, kb(modifier::LEFT_SHIFT, &[0x1F])), (Layout::EnGb, kb(modifier::LEFT_SHIFT, &[0x34]))] {
        let (rx, link) = start().await;
        run(&link, &mac(vec![Step::Type("@".into())]), layout, Duration::ZERO, &CancellationToken::new(), |_, _| {})
            .await
            .unwrap();
        assert_eq!(keyboards(&rx), vec![expect, kb(0, &[])], "{layout}");
    }
}

#[tokio::test(start_paused = true)]
async fn untypeable_text_sends_nothing() {
    let (rx, link) = start().await;
    let m = mac(vec![chord("Win+R"), Step::Type("£".into())]);
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap_err();
    assert!(matches!(e, MacroError::Invalid { .. }), "{e}");
    sleep(Duration::from_millis(100)).await;
    assert!(input(&rx).is_empty());
}

#[tokio::test(start_paused = true)]
async fn cancel_during_delay_releases_all() {
    let (rx, link) = start().await;
    let cancel = CancellationToken::new();
    let m = mac(vec![
        Step::Press(chord_keys("Shift").unwrap()),
        Step::Delay(Duration::from_secs(30)),
        Step::Release(chord_keys("Shift").unwrap()),
        chord("A"),
    ]);
    let c2 = cancel.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(500)).await;
        c2.cancel();
    });
    let mut last = (0, 0);
    let t0 = Instant::now();
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &cancel, |d, t| last = (d, t)).await.unwrap_err();
    assert!(matches!(e, MacroError::Cancelled));
    assert!(Instant::now() - t0 < Duration::from_secs(1), "cancel must interrupt the delay");
    assert_eq!(last, (1, 4));
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(msgs, vec![HostMsg::Keyboard(kb(modifier::LEFT_SHIFT, &[])), HostMsg::ReleaseAll]);
}

#[tokio::test(start_paused = true)]
async fn cancel_while_typing_stops_quickly() {
    let (rx, link) = start().await;
    let cancel = CancellationToken::new();
    let text = "x".repeat(200);
    let m = mac(vec![Step::Type(text), chord("Enter")]);
    let c2 = cancel.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(100)).await;
        c2.cancel();
    });
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &cancel, |_, _| {}).await.unwrap_err();
    assert!(matches!(e, MacroError::Cancelled));
    sleep(Duration::from_millis(200)).await;
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(msgs.last(), Some(&HostMsg::ReleaseAll));
    let typed = msgs.iter().filter(|m| **m == HostMsg::Keyboard(kb(0, &[0x1B]))).count();
    assert!(typed > 0 && typed < 20, "{typed} keys typed");
    assert!(!msgs.contains(&HostMsg::Keyboard(kb(0, &[0x28]))), "Enter must not be sent");
}

#[tokio::test(start_paused = true)]
async fn already_cancelled_sends_only_release() {
    let (rx, link) = start().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let e = run(&link, &mac(vec![chord("A")]), Layout::EnUs, Duration::ZERO, &cancel, |_, _| {}).await.unwrap_err();
    assert!(matches!(e, MacroError::Cancelled));
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(msgs, vec![HostMsg::ReleaseAll]);
}

#[tokio::test(start_paused = true)]
async fn step_error_releases_held_keys() {
    let (rx, link) = start().await;
    rx.set_auto_sync_ack(false); // every Sync times out
    let m = mac(vec![Step::Press(chord_keys("Ctrl").unwrap()), Step::Release(chord_keys("Ctrl").unwrap())]);
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap_err();
    assert!(matches!(e, MacroError::Link(_)), "{e}");
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(msgs, vec![HostMsg::Keyboard(kb(modifier::LEFT_CTRL, &[])), HostMsg::ReleaseAll]);
}

#[tokio::test(start_paused = true)]
async fn chord_on_top_of_held_keys() {
    let (rx, link) = start().await;
    let s = modifier::LEFT_SHIFT;
    let m = mac(vec![Step::Press(chord_keys("Shift").unwrap()), chord("Tab"), chord("Tab")]);
    run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap();
    assert_eq!(keyboards(&rx), vec![kb(s, &[]), kb(s, &[TAB]), kb(s, &[]), kb(s, &[TAB]), kb(s, &[])]);
    // Shift was still held at the end: released.
    assert_eq!(input(&rx).last().unwrap().1, HostMsg::ReleaseAll);
}

#[tokio::test(start_paused = true)]
async fn media_and_power_keys() {
    let (rx, link) = start().await;
    let m = mac(vec![chord("VolumeUp"), chord("Sleep")]);
    run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap();
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert!(msgs.contains(&HostMsg::Consumer(0xE9)), "{msgs:?}");
    assert!(msgs.contains(&HostMsg::System(0x82)), "{msgs:?}");
    assert_eq!(msgs.iter().rev().find(|m| matches!(m, HostMsg::Consumer(_))), Some(&HostMsg::Consumer(0)));
    assert_eq!(msgs.iter().rev().find(|m| matches!(m, HostMsg::System(_))), Some(&HostMsg::System(0)));
}

#[tokio::test(start_paused = true)]
async fn builtin_macro_runs() {
    let (rx, link) = start().await;
    let set = MacroSet::builtin();
    let m = set.find("Open Notepad", None).unwrap();
    run(&link, m, Layout::EnGb, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap();
    let k = keyboards(&rx);
    assert_eq!(k.first(), Some(&kb(modifier::LEFT_GUI, &[])));
    assert_eq!(k.last(), Some(&kb(0, &[])));
    assert!(k.contains(&kb(0, &[0x28])));
}

#[tokio::test(start_paused = true)]
async fn inactive_link_is_an_error() {
    let rx = MockReceiver::new(ID, PSK);
    rx.fail_next_connects(1000);
    let (link, _ev) = Link::spawn(rx.connector(), LinkConfig::new(ID, PSK), None);
    let e = run(&link, &mac(vec![chord("A")]), Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {})
        .await
        .unwrap_err();
    assert!(matches!(e, MacroError::Link(hidcast_link::LinkError::NotActive)), "{e}");
}
