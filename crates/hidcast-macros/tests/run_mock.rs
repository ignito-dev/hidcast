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

/// `press` followed by `type` doesn't run at all: typing sends each
/// character alone on the keyboard report, which would let go of the pressed
/// keys, so the macro is refused before anything is sent. A held media key
/// counts too.
#[tokio::test(start_paused = true)]
async fn type_while_keys_are_pressed_is_refused() {
    let (rx, link) = start().await;
    for key in ["Shift", "VolumeUp"] {
        let m = mac(vec![
            Step::Press(chord_keys(key).unwrap()),
            Step::Type("a".into()),
            Step::Release(chord_keys(key).unwrap()),
        ]);
        let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap_err();
        assert!(matches!(e, MacroError::Invalid { .. }), "{e}");
    }
    sleep(Duration::from_millis(100)).await;
    assert!(input(&rx).is_empty());
}

/// What `press` does: the keys stay down, on their reports, through chords
/// and pauses until their `release`; text typed after that is unaffected.
#[tokio::test(start_paused = true)]
async fn pressed_keys_stay_down_until_released() {
    let (rx, link) = start().await;
    let s = modifier::LEFT_SHIFT;
    let m = mac(vec![
        Step::Press(chord_keys("Shift").unwrap()),
        Step::Press(chord_keys("VolumeUp").unwrap()),
        chord("Tab"),
        Step::Delay(Duration::from_millis(100)),
        Step::Release(chord_keys("Shift").unwrap()),
        Step::Release(chord_keys("VolumeUp").unwrap()),
        Step::Type("a".into()),
    ]);
    run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap();
    sleep(Duration::from_millis(50)).await;
    let msgs = input(&rx);
    assert_eq!(
        msgs.iter().map(|(_, m)| m.clone()).collect::<Vec<_>>(),
        vec![
            HostMsg::Keyboard(kb(s, &[])),
            HostMsg::Consumer(0xE9),
            HostMsg::Keyboard(kb(s, &[TAB])),
            HostMsg::Keyboard(kb(s, &[])),
            HostMsg::Keyboard(kb(0, &[])),
            HostMsg::Consumer(0),
            HostMsg::Keyboard(kb(0, &[0x04])),
            HostMsg::Keyboard(kb(0, &[])),
        ]
    );
    // Shift was down for the whole pause.
    assert!(msgs[4].0 - msgs[3].0 >= Duration::from_millis(100));
}

/// The macro owns the keyboard from its first step to its last, `press`
/// steps and pauses included: keys the user holds are released for its
/// duration, a key tapped meanwhile is not sent, and what the user holds at
/// the end is pressed again.
#[tokio::test(start_paused = true)]
async fn live_keys_stay_out_of_a_macro_and_return_after_it() {
    let (rx, link) = start().await;
    let (shift, alt, ctrl) = (modifier::LEFT_SHIFT, modifier::LEFT_ALT, modifier::LEFT_CTRL);
    link.set_keyboard(kb(shift, &[]));
    link.set_consumer(0xE9);
    sleep(Duration::from_millis(20)).await;
    rx.clear_log();

    let m = mac(vec![
        Step::Press(chord_keys("Ctrl").unwrap()),
        Step::Delay(Duration::from_millis(100)),
        Step::Release(chord_keys("Ctrl").unwrap()),
        chord("Tab"),
    ]);
    let user = async {
        // During the pause, with Ctrl held by the macro: a tap on X, then
        // Alt goes down next to Shift and the media key is let go of.
        sleep(Duration::from_millis(50)).await;
        link.set_keyboard(kb(shift, &[0x1B]));
        sleep(Duration::from_millis(1)).await;
        link.set_keyboard(kb(shift, &[]));
        sleep(Duration::from_millis(1)).await;
        link.set_keyboard(kb(shift | alt, &[]));
        link.set_consumer(0);
    };
    let cancel = CancellationToken::new();
    let (r, ()) = tokio::join!(run(&link, &m, Layout::EnUs, Duration::ZERO, &cancel, |_, _| {}), user);
    r.unwrap();
    sleep(Duration::from_millis(50)).await;

    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(
        msgs,
        vec![
            // The macro starts with nothing held.
            HostMsg::Keyboard(kb(0, &[])),
            HostMsg::Consumer(0),
            HostMsg::Keyboard(kb(ctrl, &[])),
            HostMsg::Keyboard(kb(0, &[])),
            HostMsg::Keyboard(kb(0, &[TAB])),
            HostMsg::Keyboard(kb(0, &[])),
            // Over: what the user holds now.
            HostMsg::Keyboard(kb(shift | alt, &[])),
        ]
    );
}

/// The macro is cancelled while the user holds a modifier (they were
/// holding it when they started the macro, or pressed it since). The macro's
/// keys go up, the user's modifier is down again, and it follows the
/// physical key from there.
#[tokio::test(start_paused = true)]
async fn cancelled_macro_releases_its_keys_and_gives_the_user_theirs_back() {
    let (rx, link) = start().await;
    let (shift, ctrl) = (modifier::LEFT_SHIFT, modifier::LEFT_CTRL);
    link.set_keyboard(kb(shift, &[]));
    sleep(Duration::from_millis(20)).await;
    rx.clear_log();

    let cancel = CancellationToken::new();
    let m = mac(vec![
        Step::Press(chord_keys("Ctrl").unwrap()),
        Step::Press(chord_keys("VolumeUp").unwrap()),
        Step::Delay(Duration::from_secs(30)),
        chord("A"),
    ]);
    let user = async {
        sleep(Duration::from_millis(500)).await;
        cancel.cancel();
    };
    let (r, ()) = tokio::join!(run(&link, &m, Layout::EnUs, Duration::ZERO, &cancel, |_, _| {}), user);
    assert!(matches!(r, Err(MacroError::Cancelled)));
    // `run` returns only once the receiver has confirmed all of this.
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(
        msgs,
        vec![
            HostMsg::Keyboard(kb(0, &[])),
            HostMsg::Keyboard(kb(ctrl, &[])),
            HostMsg::Consumer(0xE9),
            HostMsg::ReleaseAll,
            HostMsg::Keyboard(kb(shift, &[])),
        ]
    );

    rx.clear_log();
    link.set_keyboard(kb(0, &[]));
    sleep(Duration::from_millis(20)).await;
    assert_eq!(keyboards(&rx), vec![kb(0, &[])], "Shift goes up when the user lets go of it");
}

/// The same when a step fails, and when the caller drops the run.
#[tokio::test(start_paused = true)]
async fn failed_and_dropped_macros_give_the_user_their_keys_back() {
    let (rx, link) = start().await;
    let (shift, ctrl) = (modifier::LEFT_SHIFT, modifier::LEFT_CTRL);
    let m = mac(vec![Step::Press(chord_keys("Ctrl").unwrap()), Step::Delay(Duration::from_secs(30))]);
    link.set_keyboard(kb(shift, &[]));
    sleep(Duration::from_millis(20)).await;
    let aftermath = vec![
        HostMsg::Keyboard(kb(0, &[])),
        HostMsg::Keyboard(kb(ctrl, &[])),
        HostMsg::ReleaseAll,
        HostMsg::Keyboard(kb(shift, &[])),
    ];

    // The receiver stops acknowledging: the `press` step fails.
    rx.clear_log();
    rx.set_auto_sync_ack(false);
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap_err();
    assert!(matches!(e, MacroError::Link(_)), "{e}");
    sleep(Duration::from_millis(20)).await;
    assert_eq!(input(&rx).into_iter().map(|(_, m)| m).collect::<Vec<_>>(), aftermath);

    // The app aborts the task that runs the macro, mid-pause.
    rx.clear_log();
    rx.set_auto_sync_ack(true);
    let r = timeout(
        Duration::from_millis(500),
        run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}),
    )
    .await;
    assert!(r.is_err(), "still in its pause");
    sleep(Duration::from_millis(20)).await;
    assert_eq!(input(&rx).into_iter().map(|(_, m)| m).collect::<Vec<_>>(), aftermath);
}

/// A macro takes its turn after text that is being typed, `press` steps
/// too; and cancelling it while it waits sends nothing, in particular no
/// `ReleaseAll` into the middle of that text.
#[tokio::test(start_paused = true)]
async fn macro_waits_for_typing_and_can_be_cancelled_while_it_waits() {
    let (rx, link) = start().await;
    let s = modifier::LEFT_SHIFT;
    let m = mac(vec![Step::Press(chord_keys("Shift").unwrap()), Step::Release(chord_keys("Shift").unwrap())]);
    let typed = vec![kb(0, &[0x04]), kb(0, &[]), kb(0, &[0x05]), kb(0, &[]), kb(0, &[0x06]), kb(0, &[])];

    let typing = tokio::spawn({
        let link = link.clone();
        async move { link.type_text("abc", Layout::EnUs).await }
    });
    sleep(Duration::from_millis(15)).await; // "a" is down
    run(&link, &m, Layout::EnUs, Duration::ZERO, &CancellationToken::new(), |_, _| {}).await.unwrap();
    typing.await.unwrap().unwrap();
    let mut want = typed.clone();
    want.extend([kb(s, &[]), kb(0, &[])]);
    assert_eq!(keyboards(&rx), want);

    rx.clear_log();
    let typing = tokio::spawn({
        let link = link.clone();
        async move { link.type_text("abc", Layout::EnUs).await }
    });
    sleep(Duration::from_millis(15)).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut progress = Vec::new();
    let e = run(&link, &m, Layout::EnUs, Duration::ZERO, &cancel, |d, t| progress.push((d, t))).await.unwrap_err();
    assert!(matches!(e, MacroError::Cancelled));
    assert!(progress.is_empty(), "it never started");
    typing.await.unwrap().unwrap();
    sleep(Duration::from_millis(50)).await;
    let msgs: Vec<_> = input(&rx).into_iter().map(|(_, m)| m).collect();
    assert_eq!(msgs, typed.into_iter().map(HostMsg::Keyboard).collect::<Vec<_>>());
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
