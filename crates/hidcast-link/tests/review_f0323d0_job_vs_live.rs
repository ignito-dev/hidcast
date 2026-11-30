//! Review of f0323d0, finding M1 (desktop half): a chord or typing job and
//! live keyboard input (the capture pump's `set_keyboard`) wrote the same
//! "desired keyboard" slot. A modifier pressed while a job ran could replace
//! a stroke the job then reported as typed, and the job's releases let go of
//! keys the user still held.
//!
//! These tests assert the CORRECT behaviour: while a job runs it alone
//! decides what the keyboard, consumer and system reports say; live state is
//! remembered and asserted again when the job ends, fails or is dropped.

use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Layout, Link, LinkConfig, LinkEvent, LinkHandle};
use hidcast_proto::hid::{KeyboardReport, modifier, usage};
use hidcast_proto::msg::HostMsg;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{sleep, timeout};

const ID: u64 = 0x1122_3344_5566_7788;
const PSK: [u8; 32] = [0x42; 32];
const KEY_A: u8 = 0x04;
const KEY_B: u8 = 0x05;
const KEY_X: u8 = 0x1B;

type Events = UnboundedReceiver<LinkEvent>;

async fn start(rx: &MockReceiver) -> (LinkHandle, Events) {
    let (link, mut ev) = Link::spawn(rx.connector(), LinkConfig::new(ID, PSK), None);
    loop {
        let e = timeout(Duration::from_secs(60), ev.recv()).await.expect("event timeout").expect("events closed");
        if e == LinkEvent::Active {
            return (link, ev);
        }
    }
}

fn kb(modifiers: u8, keys: &[u8]) -> KeyboardReport {
    let mut k = [0u8; 6];
    k[..keys.len()].copy_from_slice(keys);
    KeyboardReport { modifiers, keys: k }
}

fn keyboards(msgs: &[HostMsg]) -> Vec<KeyboardReport> {
    msgs.iter().filter_map(|m| if let HostMsg::Keyboard(k) = m { Some(*k) } else { None }).collect()
}

const E: KeyboardReport = KeyboardReport::EMPTY;

fn shift() -> KeyboardReport {
    kb(modifier::LEFT_SHIFT, &[])
}

/// Type "a" while both write slots are busy, so the job's first report waits
/// in the actor; the user presses Shift (and keeps it down) before a slot
/// frees up. Returns what `type_text` said and every keyboard report the
/// receiver saw.
async fn shift_pressed_while_a_stroke_waits_for_a_write_slot() -> (hidcast_link::Result<()>, Vec<KeyboardReport>) {
    let rx = MockReceiver::new(ID, PSK);
    let (link, _ev) = start(&rx).await;

    // No write slot: two frames in flight, the first completes in 50 ms.
    rx.set_write_latency(Duration::from_millis(50));
    link.identify();
    link.set_consumer(0x00E9);
    sleep(Duration::from_millis(1)).await;
    assert_eq!(link.stats().max_in_flight, 2, "both write slots are taken");
    rx.clear_log();

    let typing = tokio::spawn({
        let link = link.clone();
        async move { link.type_text("a", Layout::EnUs).await }
    });
    sleep(Duration::from_millis(1)).await;
    link.set_keyboard(shift());
    let r = typing.await.unwrap();
    sleep(Duration::from_millis(500)).await;
    (r, keyboards(&rx.received()))
}

/// A job that returns `Ok` has typed its text.
#[tokio::test(start_paused = true)]
async fn typing_that_reports_success_has_typed_its_character() {
    let (r, k) = shift_pressed_while_a_stroke_waits_for_a_write_slot().await;
    assert!(
        r.is_err() || k.contains(&kb(0, &[KEY_A])),
        "type_text returned Ok but the receiver never saw 'a'; keyboard reports: {k:?}"
    );
}

/// The user still holds Shift when the job ends, so the target must too; and
/// Shift must not have been mixed into the typed text.
#[tokio::test(start_paused = true)]
async fn modifier_pressed_during_typing_is_held_afterwards_and_not_before() {
    let (r, k) = shift_pressed_while_a_stroke_waits_for_a_write_slot().await;
    r.expect("typing succeeds");
    assert_eq!(k, vec![kb(0, &[KEY_A]), E, shift()]);
}

/// No held-back writes: Shift is down on the target before the chord starts
/// and is never let go. The chord goes out on its own and hands Shift back.
#[tokio::test(start_paused = true)]
async fn modifier_held_before_a_chord_is_restored_after_it() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, _ev) = start(&rx).await;
    link.set_keyboard(shift());
    link.set_consumer(0x00E9); // a media key is held too
    sleep(Duration::from_millis(20)).await;

    let keys = [
        HidKey::Keyboard(usage::LEFT_CTRL),
        HidKey::Keyboard(usage::LEFT_ALT),
        HidKey::Keyboard(usage::DELETE),
        HidKey::Consumer(0x00CD), // Play/Pause
    ];
    link.send_chord(&keys).await.unwrap();
    sleep(Duration::from_millis(20)).await;

    let msgs = rx.received();
    let ca = modifier::LEFT_CTRL | modifier::LEFT_ALT;
    assert_eq!(
        keyboards(&msgs),
        vec![shift(), kb(modifier::LEFT_CTRL, &[]), kb(ca, &[]), kb(ca, &[usage::DELETE]), E, shift()],
        "the chord is sent without the held Shift, which is pressed again afterwards"
    );
    let consumer: Vec<u16> = msgs.iter().filter_map(|m| if let HostMsg::Consumer(u) = m { Some(*u) } else { None }).collect();
    assert_eq!(consumer, vec![0x00E9, 0x00CD, 0, 0x00E9]);
}

/// The documented rule for input made entirely during a job: it is not
/// sent. Nothing but the typed text reaches the target.
#[tokio::test(start_paused = true)]
async fn key_tapped_during_typing_is_not_sent() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, _ev) = start(&rx).await;
    rx.set_write_latency(Duration::from_millis(2));

    let typing = tokio::spawn({
        let link = link.clone();
        async move { link.type_text("ab", Layout::EnUs).await }
    });
    sleep(Duration::from_millis(1)).await; // the job has started
    // One tap per 3 ms while the job runs: some land while a stroke is down,
    // some while it waits for its acknowledgement, some between strokes.
    for _ in 0..12 {
        link.set_keyboard(kb(0, &[KEY_X]));
        sleep(Duration::from_millis(1)).await;
        link.set_keyboard(E);
        link.set_consumer(0x00E9);
        link.set_system(0x82);
        sleep(Duration::from_millis(1)).await;
        link.set_consumer(0);
        link.set_system(0);
        sleep(Duration::from_millis(1)).await;
    }
    assert!(!typing.is_finished(), "every tap was made while the job ran");
    typing.await.unwrap().expect("typing succeeds");
    sleep(Duration::from_millis(100)).await;

    let msgs = rx.received();
    assert_eq!(keyboards(&msgs), vec![kb(0, &[KEY_A]), E, kb(0, &[KEY_B]), E]);
    assert!(
        !msgs.iter().any(|m| matches!(m, HostMsg::Consumer(_) | HostMsg::System(_))),
        "media and system keys tapped during the job leaked: {msgs:?}"
    );
}

/// A job that fails releases everything on the target, then what the user
/// physically holds is pressed again.
#[tokio::test(start_paused = true)]
async fn failed_chord_releases_everything_then_restores_live_state() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, _ev) = start(&rx).await;
    link.set_keyboard(shift());
    sleep(Duration::from_millis(20)).await;
    rx.set_auto_sync_ack(false);
    rx.clear_log();

    assert!(link.send_chord(&[HidKey::Keyboard(usage::LEFT_GUI), HidKey::Keyboard(0x0F)]).await.is_err());
    sleep(Duration::from_millis(20)).await;

    let relevant: Vec<HostMsg> =
        rx.received().into_iter().filter(|m| matches!(m, HostMsg::Keyboard(_) | HostMsg::ReleaseAll)).collect();
    assert_eq!(
        relevant,
        vec![HostMsg::Keyboard(kb(modifier::LEFT_GUI, &[])), HostMsg::ReleaseAll, HostMsg::Keyboard(shift())]
    );
}

/// The caller gives up on a job part-way (the app aborts its typing task, a
/// macro is cancelled): the key that was down must not stay down, and live
/// state comes back.
#[tokio::test(start_paused = true)]
async fn dropped_typing_job_releases_its_key_and_restores_live_state() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, _ev) = start(&rx).await;
    link.set_keyboard(shift());
    sleep(Duration::from_millis(20)).await;
    rx.clear_log();

    // 10 ms per press and per release: 5 ms in, 'a' is down.
    assert!(timeout(Duration::from_millis(5), link.type_text("aaaa", Layout::EnUs)).await.is_err());
    sleep(Duration::from_millis(200)).await;

    let relevant: Vec<HostMsg> =
        rx.received().into_iter().filter(|m| matches!(m, HostMsg::Keyboard(_) | HostMsg::ReleaseAll)).collect();
    assert_eq!(
        relevant,
        vec![HostMsg::Keyboard(kb(0, &[KEY_A])), HostMsg::ReleaseAll, HostMsg::Keyboard(shift())],
        "nothing more is typed, 'a' is released, Shift is held again"
    );

    // The next job starts from a clean slate.
    rx.clear_log();
    link.type_text("b", Layout::EnUs).await.unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(keyboards(&rx.received()), vec![kb(0, &[KEY_B]), E, shift()]);
}
