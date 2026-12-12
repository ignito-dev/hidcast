//! `Mode::PendingGrab` at the router: the hotkey was pressed while a key or
//! button was still down, so the grab waits (Linux, where `EVIOCGRAB` with a
//! key held would leave it stuck on the local desktop).
//!
//! While it waits, input is local and nothing is captured: every key and
//! button is passed to the local OS, nothing is emitted for the target and
//! the backend is not asked to grab. The app shows this as its own phase,
//! not as "captured". The wait is limited
//! (`RouterConfig::pending_grab_timeout`), so a key whose release never
//! arrives cannot keep the router waiting, and a device that disappears has
//! its keys released for it by the backend.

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

fn hotkey(r: &Router, now: Instant) {
    for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
        r.handle_at(key(u, true), now);
    }
    for u in [usage::F12, usage::LEFT_SHIFT, usage::LEFT_CTRL] {
        r.handle_at(key(u, false), now);
    }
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
    assert_eq!(r.mode(), Mode::PendingGrab);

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

    // Still waiting just before the limit...
    now += Duration::from_millis(4900);
    r.tick(now);
    assert_eq!(r.mode(), Mode::PendingGrab);
    assert!(out().is_empty());

    // ... and releasing the last held key in time starts the real grab.
    r.handle_at(key(usage::LEFT_SHIFT, false), now);
    assert_eq!(r.mode(), Mode::Grabbed);
    assert!(r.wants_grab());
    assert_eq!(out(), vec![Output::Engaged]);
    assert_eq!(r.handle_at(key(KEY_A, true), now), Verdict::Swallow);
    assert_eq!(out(), vec![Output::Keyboard(KeyboardReport { modifiers: 0, keys: [KEY_A, 0, 0, 0, 0, 0] })]);
}

#[test]
fn pending_grab_gives_up_after_its_time_limit() {
    let (r, out) = linux_router();
    let mut now = Instant::now();
    for u in [usage::LEFT_CTRL, usage::LEFT_SHIFT, usage::F12] {
        r.handle_at(key(u, true), now);
    }
    assert_eq!(r.mode(), Mode::PendingGrab);

    now += Duration::from_secs(5);
    r.tick(now);
    assert_eq!(r.mode(), Mode::Released, "back to released, and it says why");
    assert_eq!(out(), vec![Output::Released(ReleaseReason::PendingTimeout)]);

    // Letting go now does not start the grab that was given up on, however
    // long ago that was.
    for u in [usage::F12, usage::LEFT_SHIFT, usage::LEFT_CTRL] {
        r.handle_at(key(u, false), now);
    }
    for _ in 0..3600 {
        now += Duration::from_secs(1);
        r.tick(now);
    }
    assert_eq!(r.mode(), Mode::Released);
    assert!(!r.wants_grab());
    assert!(out().is_empty());
}

/// A key whose release never arrives must not park the router in
/// `PendingGrab` permanently: each attempt times out after the configured
/// limit, and once the backend emits the release for a vanished device the
/// next attempt grabs normally.
#[test]
fn a_key_up_that_never_arrives_does_not_park_the_router() {
    let (r, out) = linux_router();
    let mut now = Instant::now();

    r.handle_at(key(KEY_A, true), now); // ... and no key-up follows.
    hotkey(&r, now);
    assert_eq!(r.mode(), Mode::PendingGrab, "hotkey fully released, still not grabbed");
    assert!(!r.wants_grab());
    assert!(out().is_empty());

    // Pressing the hotkey again cancels the pending grab.
    hotkey(&r, now);
    assert_eq!(r.mode(), Mode::Released);
    assert_eq!(out(), vec![Output::Released(ReleaseReason::PendingCancelled)]);

    // Another attempt waits again, and then gives up by itself.
    hotkey(&r, now);
    assert_eq!(r.mode(), Mode::PendingGrab);
    now += Duration::from_secs(5);
    r.tick(now);
    assert_eq!(r.mode(), Mode::Released);
    assert_eq!(out(), vec![Output::Released(ReleaseReason::PendingTimeout)]);

    // Once the backend releases the vanished device's key
    // (`Held::release_all` in `backend/linux.rs`), the next attempt grabs.
    assert_eq!(r.handle_at(key(KEY_A, false), now), Verdict::Pass);
    hotkey(&r, now);
    assert_eq!(r.mode(), Mode::Grabbed);
    assert_eq!(out(), vec![Output::Engaged]);
}

/// The same release arriving while the router waits finishes the wait.
#[test]
fn releasing_a_vanished_devices_key_finishes_a_pending_grab() {
    let (r, out) = linux_router();
    let now = Instant::now();
    r.handle_at(key(KEY_A, true), now);
    hotkey(&r, now);
    assert_eq!(r.mode(), Mode::PendingGrab);
    r.handle_at(key(KEY_A, false), now);
    assert_eq!(r.mode(), Mode::Grabbed);
    assert_eq!(out(), vec![Output::Engaged]);
}
