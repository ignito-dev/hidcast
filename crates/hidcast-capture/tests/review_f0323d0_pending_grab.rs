//! Review of f0323d0, finding D2 (b): what `Mode::PendingGrab` means at the
//! router, i.e. what `hidcast-app` labels "Captured" (`Phase::Captured`,
//! `controller/mod.rs:2005`, "Everything you type goes to <target>").
//!
//! Characterisation only: these tests pass at f0323d0. The router behaves as
//! documented; the defect is the app's label for this state. They pin down
//! the facts the label gets wrong: in `PendingGrab` every key and button is
//! passed to the local OS, nothing is emitted for the target, the backend is
//! not asked to grab, and no timeout ever ends the state.

use std::time::{Duration, Instant};

use hidcast_capture::{EventSink, HidKey, HotkeyConfig, Mode, OsKey, Output, RawEvent, ReleaseReason, Router, RouterConfig, Verdict};
use hidcast_proto::hid::{KeyboardReport, button, usage};

const KEY_A: u8 = 0x04;
const KEY_P: u8 = 0x13;

fn key(u: u8, down: bool) -> RawEvent {
    RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down, repeat: false }
}

/// The Linux configuration (`defer_grab_until_idle: true` is the Linux
/// default), with a chord hotkey.
fn linux_router() -> (std::sync::Arc<Router>, impl Fn() -> Vec<Output>) {
    let (r, rx) = Router::new(RouterConfig {
        defer_grab_until_idle: true,
        hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
        ..Default::default()
    });
    (r, move || rx.try_iter().collect())
}

#[test]
fn pending_grab_is_local_input_not_capture() {
    let (r, out) = linux_router();
    let mut now = Instant::now();

    // The user holds a key (here Shift is simply kept down) while engaging.
    for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
        r.handle_at(key(u, true), now);
    }
    r.handle_at(key(usage::F12, false), now);
    r.handle_at(key(usage::LEFT_CTRL, false), now);
    assert_eq!(r.mode(), Mode::PendingGrab, "the app shows Phase::Captured for this mode");

    // Typing now: the local OS gets every key, the target gets nothing.
    for u in [KEY_P, KEY_A] {
        assert_eq!(r.handle_at(key(u, true), now), Verdict::Pass);
        assert_eq!(r.handle_at(key(u, false), now), Verdict::Pass);
    }
    assert_eq!(r.handle_at(RawEvent::MouseButton { button: button::LEFT, down: true }, now), Verdict::Pass);
    assert_eq!(r.handle_at(RawEvent::MouseButton { button: button::LEFT, down: false }, now), Verdict::Pass);
    assert_eq!(r.handle_at(RawEvent::MouseMove { dx: 5, dy: 5 }, now), Verdict::Pass);
    assert!(out().is_empty(), "nothing is sent to the target and no Engaged is announced");
    assert!(!r.is_grabbed());
    assert!(!r.wants_grab(), "the evdev backend is not asked for EVIOCGRAB");
    assert!(!r.mouse().is_pending());

    // No timeout ends the pending state: an hour later it is unchanged.
    for _ in 0..3600 {
        now += Duration::from_secs(1);
        r.tick(now);
    }
    assert_eq!(r.mode(), Mode::PendingGrab);
    assert_eq!(r.handle_at(key(KEY_A, true), now), Verdict::Pass);
    assert_eq!(r.handle_at(key(KEY_A, false), now), Verdict::Pass);
    assert!(out().is_empty());

    // Only releasing the last held key starts the real grab.
    r.handle_at(key(usage::LEFT_SHIFT, false), now);
    assert_eq!(r.mode(), Mode::Grabbed);
    assert!(r.wants_grab());
    assert_eq!(out(), vec![Output::Engaged]);
    assert_eq!(r.handle_at(key(KEY_A, true), now), Verdict::Swallow);
    assert_eq!(out(), vec![Output::Keyboard(KeyboardReport { modifiers: 0, keys: [KEY_A, 0, 0, 0, 0, 0] })]);
}

/// A key whose release the router never sees (its device went away while it
/// was held: `backend/linux.rs:319` drops a dead device without releasing
/// its keys) keeps every later engage in `PendingGrab`, until that same key
/// is pressed and released again.
#[test]
fn a_key_up_that_never_arrives_parks_every_engage_in_pending() {
    let (r, out) = linux_router();
    let now = Instant::now();
    let hotkey = |r: &Router| {
        for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
            r.handle_at(key(u, true), now);
        }
        for u in [usage::F12, usage::LEFT_SHIFT, usage::LEFT_CTRL] {
            r.handle_at(key(u, false), now);
        }
    };

    r.handle_at(key(KEY_A, true), now); // ... and its keyboard is unplugged: no key-up.
    hotkey(&r);
    assert_eq!(r.mode(), Mode::PendingGrab, "hotkey fully released, still not grabbed");
    assert!(!r.wants_grab());
    assert!(out().is_empty());

    // The hotkey again only cancels; a third press parks it again.
    hotkey(&r);
    assert_eq!(r.mode(), Mode::Released);
    assert_eq!(out(), vec![Output::Released(ReleaseReason::PendingCancelled)]);
    hotkey(&r);
    assert_eq!(r.mode(), Mode::PendingGrab);

    // Tapping the stuck key heals it.
    r.handle_at(key(KEY_A, true), now);
    r.handle_at(key(KEY_A, false), now);
    assert_eq!(r.mode(), Mode::Grabbed);
}
