//! Review of f0323d0, finding D1 (desktop half): a key tap or a click whose
//! press and release both reach the link before the press was sent is
//! collapsed into its release, so the target never sees the press.
//!
//! These tests assert the CORRECT behaviour (every press and every release
//! reaches the receiver once, in order), so they fail while the finding
//! stands.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hidcast_capture::{EventSink, HidKey, HotkeyConfig, OsKey, Output, RawEvent, Router, RouterConfig};
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Link, LinkConfig, LinkEvent, LinkHandle, MouseSource};
use hidcast_proto::hid::{KeyboardReport, MouseAccumulator, button, usage};
use hidcast_proto::msg::HostMsg;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{sleep, timeout};

const ID: u64 = 0x1122_3344_5566_7788;
const PSK: [u8; 32] = [0x42; 32];
const KEY_A: u8 = 0x04;
const KEY_B: u8 = 0x05;
const CAPS_LOCK: u8 = 0x39;

type Events = UnboundedReceiver<LinkEvent>;

fn start(rx: &MockReceiver, mouse: Option<Arc<dyn MouseSource>>) -> (LinkHandle, Events) {
    Link::spawn(rx.connector(), LinkConfig::new(ID, PSK), mouse)
}

async fn active(ev: &mut Events) {
    loop {
        let e = timeout(Duration::from_secs(60), ev.recv()).await.expect("event timeout").expect("events closed");
        if e == LinkEvent::Active {
            return;
        }
    }
}

fn kb(keys: &[u8]) -> KeyboardReport {
    let mut k = [0u8; 6];
    k[..keys.len()].copy_from_slice(keys);
    KeyboardReport { modifiers: 0, keys: k }
}

fn keyboards(msgs: &[HostMsg]) -> Vec<KeyboardReport> {
    msgs.iter().filter_map(|m| if let HostMsg::Keyboard(k) = m { Some(*k) } else { None }).collect()
}

/// The button masks the target saw, consecutive duplicates removed (motion
/// reports repeat the mask), starting from "nothing held".
fn button_transitions(msgs: &[HostMsg]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0u8;
    for m in msgs {
        if let HostMsg::Mouse(r) = m
            && r.buttons != last
        {
            out.push(r.buttons);
            last = r.buttons;
        }
    }
    out
}

/// The review's acceptance check: hold back Bluetooth writes, submit a
/// complete tap, a click and two repeated taps, then drain.
///
/// Both write slots are occupied first (two frames, 50 ms each), then every
/// event is submitted 1 ms apart so the actor handles each command on its
/// own: what collapses here is the `Desired` snapshot waiting for a slot.
#[tokio::test(start_paused = true)]
async fn held_back_writes_keep_every_press_and_release() {
    let rx = MockReceiver::new(ID, PSK);
    let acc = Arc::new(Mutex::new(MouseAccumulator::new()));
    let (link, mut ev) = start(&rx, Some(acc.clone() as Arc<dyn MouseSource>));
    active(&mut ev).await;

    // No write slot: two frames in flight, the first completes in 50 ms.
    rx.set_write_latency(Duration::from_millis(50));
    link.set_consumer(0x00E9);
    link.identify();
    sleep(Duration::from_millis(1)).await;
    assert_eq!(link.stats().max_in_flight, 2, "both write slots are taken");
    rx.clear_log();

    let step = Duration::from_millis(1);
    // A complete tap.
    link.set_keyboard(kb(&[KEY_A]));
    sleep(step).await;
    link.set_keyboard(KeyboardReport::EMPTY);
    sleep(step).await;
    // A click.
    acc.lock().unwrap().set_button(button::LEFT, true);
    link.mouse_dirty();
    sleep(step).await;
    acc.lock().unwrap().set_button(button::LEFT, false);
    link.mouse_dirty();
    sleep(step).await;
    // Two repeated taps of the same key.
    for _ in 0..2 {
        link.set_keyboard(kb(&[KEY_B]));
        sleep(step).await;
        link.set_keyboard(KeyboardReport::EMPTY);
        sleep(step).await;
    }

    // Drain.
    sleep(Duration::from_secs(2)).await;
    let msgs = rx.received();
    assert_eq!(
        keyboards(&msgs),
        vec![kb(&[KEY_A]), KeyboardReport::EMPTY, kb(&[KEY_B]), KeyboardReport::EMPTY, kb(&[KEY_B]), KeyboardReport::EMPTY],
        "every key press and release must reach the target once, in order"
    );
    assert_eq!(button_transitions(&msgs), vec![button::LEFT, 0], "the click must reach the target");
}

/// No backlog at all: the link is idle with both write slots free. A press
/// and its release are submitted back to back (what the macOS backend does
/// for Caps Lock, `backend/macos.rs:353`), so both commands sit in the
/// channel when the actor wakes and its `try_recv` drain (`link.rs:813`)
/// applies both before anything is sent.
#[tokio::test(start_paused = true)]
async fn back_to_back_tap_on_an_idle_link_reaches_the_target() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, None);
    active(&mut ev).await;
    rx.clear_log();
    assert_eq!(link.stats().max_in_flight, 0, "both write slots are free when the tap arrives");

    link.set_keyboard(kb(&[CAPS_LOCK]));
    link.set_keyboard(KeyboardReport::EMPTY);
    sleep(Duration::from_millis(500)).await;

    // Press and release go out back to back, one write slot each.
    assert_eq!(link.stats().max_in_flight, 2);
    assert_eq!(keyboards(&rx.received()), vec![kb(&[CAPS_LOCK]), KeyboardReport::EMPTY]);
}

/// Same, for a click on an idle link (press and release both land in the
/// accumulator before the link pulls from it).
#[tokio::test(start_paused = true)]
async fn back_to_back_click_on_an_idle_link_reaches_the_target() {
    let rx = MockReceiver::new(ID, PSK);
    let acc = Arc::new(Mutex::new(MouseAccumulator::new()));
    let (link, mut ev) = start(&rx, Some(acc.clone() as Arc<dyn MouseSource>));
    active(&mut ev).await;
    rx.clear_log();

    acc.lock().unwrap().set_button(button::LEFT, true);
    link.mouse_dirty();
    acc.lock().unwrap().set_button(button::LEFT, false);
    link.mouse_dirty();
    sleep(Duration::from_millis(500)).await;

    assert_eq!(button_transitions(&rx.received()), vec![button::LEFT, 0]);
}

/// Same, for a media key (Consumer page) and a System Control key: both use
/// the same "latest value" slot as the keyboard snapshot.
#[tokio::test(start_paused = true)]
async fn back_to_back_media_key_tap_on_an_idle_link_reaches_the_target() {
    let rx = MockReceiver::new(ID, PSK);
    let (link, mut ev) = start(&rx, None);
    active(&mut ev).await;
    rx.clear_log();

    link.set_consumer(0x00E9); // Volume Up
    link.set_consumer(0);
    link.set_system(0x82); // Sleep
    link.set_system(0);
    sleep(Duration::from_millis(500)).await;

    let seen: Vec<HostMsg> =
        rx.received().into_iter().filter(|m| matches!(m, HostMsg::Consumer(_) | HostMsg::System(_))).collect();
    assert_eq!(seen, vec![HostMsg::Consumer(0x00E9), HostMsg::Consumer(0), HostMsg::System(0x82), HostMsg::System(0)]);
}

/// The whole desktop path in real time on real threads, with an idle,
/// zero-latency link: a "backend" thread feeds the real [`Router`], a "pump"
/// thread forwards the router's outputs to the link exactly like
/// `hidcast-app`'s `pump_loop`, and the link actor runs on a two-worker
/// runtime like the app's. `n` key taps and `n` clicks, 10 ms apart, each
/// held for `hold` (zero: down and up from one callback, the way
/// `backend/macos.rs` reports Caps Lock). Returns how many presses and
/// clicks the receiver saw.
async fn taps_through_router_and_pump_thread(n: usize, hold: Duration) -> (usize, usize) {
    let rx = MockReceiver::new(ID, PSK);
    let (router, outputs) = Router::new(RouterConfig {
        defer_grab_until_idle: false,
        hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
        ..Default::default()
    });
    let (link, mut ev) = start(&rx, Some(Arc::new(router.mouse()) as Arc<dyn MouseSource>));
    active(&mut ev).await;
    rx.clear_log();

    // hidcast-app's pump thread (controller/mod.rs:792-800).
    let l = link.clone();
    let pump = std::thread::spawn(move || {
        for o in outputs {
            match o {
                Output::Keyboard(r) => l.set_keyboard(r),
                Output::MouseDirty => l.mouse_dirty(),
                Output::Consumer(u) => l.set_consumer(u),
                Output::System(u) => l.set_system(u),
                Output::ReleaseAll => l.release_all(),
                _ => {}
            }
        }
    });

    // The capture backend's hook thread.
    let backend = std::thread::spawn(move || {
        let key = |u: u8, down: bool| RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down, repeat: false };
        let held = || {
            if !hold.is_zero() {
                std::thread::sleep(hold);
            }
        };
        for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
            router.on_event(key(u, true));
        }
        for u in [usage::F12, usage::LEFT_SHIFT, usage::LEFT_CTRL] {
            router.on_event(key(u, false));
        }
        assert!(router.is_grabbed());
        std::thread::sleep(Duration::from_millis(50));
        for _ in 0..n {
            router.on_event(key(CAPS_LOCK, true));
            held();
            router.on_event(key(CAPS_LOCK, false));
            std::thread::sleep(Duration::from_millis(10));
        }
        for _ in 0..n {
            router.on_event(RawEvent::MouseButton { button: button::LEFT, down: true });
            held();
            router.on_event(RawEvent::MouseButton { button: button::LEFT, down: false });
            std::thread::sleep(Duration::from_millis(10));
        }
        // `router` drops here: the pump thread's loop ends.
    });
    tokio::task::spawn_blocking(move || {
        backend.join().unwrap();
        pump.join().unwrap();
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(300)).await;

    let msgs = rx.received();
    let presses = keyboards(&msgs).iter().filter(|k| k.keys.contains(&CAPS_LOCK)).count();
    let clicks = button_transitions(&msgs).iter().filter(|b| **b == button::LEFT).count();
    (presses, clicks)
}

/// Down and up from one callback (macOS Caps Lock), idle link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn caps_lock_style_taps_through_router_and_pump_thread() {
    const N: usize = 100;
    let (presses, clicks) = taps_through_router_and_pump_thread(N, Duration::ZERO).await;
    eprintln!("idle link, real threads, hold 0: {presses}/{N} key presses and {clicks}/{N} clicks reached the receiver");
    assert_eq!((presses, clicks), (N, N), "presses lost on an idle link");
}

/// Control (passes at f0323d0): the same harness with each key and button
/// held for 20 ms delivers everything, so the losses above come from the
/// press/release spacing, not from the harness.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_held_taps_through_router_and_pump_thread() {
    const N: usize = 50;
    let got = taps_through_router_and_pump_thread(N, Duration::from_millis(20)).await;
    assert_eq!(got, (N, N));
}

/// Measurement only (`--ignored --nocapture`): how long a press must be held
/// on an idle, zero-latency link before it survives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "measurement, prints a table"]
async fn measure_hold_time_needed_on_an_idle_link() {
    const N: usize = 100;
    for us in [0u64, 20, 50, 100, 200, 500, 1000, 2000] {
        let (presses, clicks) = taps_through_router_and_pump_thread(N, Duration::from_micros(us)).await;
        eprintln!("hold {us:>5} us: {presses:>3}/{N} key presses, {clicks:>3}/{N} clicks");
    }
}
