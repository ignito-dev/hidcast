//! Small adapters over `hidcast-capture` that the Router doesn't (yet)
//! expose directly. Kept in one file so a Router API change is a one-file
//! fix.

use std::time::{Duration, Instant};

use hidcast_capture::{FinalKey, HidKey, HotkeyConfig, Mode, OsKey, RawEvent, ReleaseReason, Router};

/// Start a grab without the user pressing the hotkey (the "Control <target>"
/// button). The Router has no public `engage()`, so this feeds it a
/// synthetic hotkey: a double tap (or the chord) on [`OsKey::Hid`] codes,
/// which never reach the OS. Returns whether the router is now grabbing (or
/// waiting to, on Linux).
///
/// TODO(Track M): replace with `Router::engage()` if/when it exists.
pub fn engage(router: &Router, hotkey: &HotkeyConfig) -> bool {
    if router.mode() != Mode::Released {
        return true;
    }
    let now = Instant::now();
    let t0 = now.checked_sub(Duration::from_millis(8)).unwrap_or(now);
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let key = |k: HidKey, down: bool| RawEvent::Key { code: OsKey::Hid(k), down, repeat: false };
    match hotkey {
        HotkeyConfig::DoubleTap { key: k, .. } => {
            router.handle_at(key(*k, true), at(0));
            router.handle_at(key(*k, false), at(1));
            router.handle_at(key(*k, true), at(2));
            router.handle_at(key(*k, false), at(3));
        }
        HotkeyConfig::Chord(c) => {
            let mods: Vec<HidKey> = c.modifiers.iter().filter_map(|&m| mask_key(m)).collect();
            let fin = match c.key {
                FinalKey::Key(k) => Some(k),
                FinalKey::AnyModifier(m) => mask_key(m),
            };
            let mut t = 0;
            for &m in &mods {
                router.handle_at(key(m, true), at(t));
                t += 1;
            }
            if let Some(f) = fin {
                router.handle_at(key(f, true), at(t));
                router.handle_at(key(f, false), at(t + 1));
            }
            for &m in mods.iter().rev() {
                router.handle_at(key(m, false), at(t + 2));
            }
        }
    }
    router.mode() != Mode::Released
}

/// The left-most modifier usage in a modifier bit mask.
fn mask_key(mask: u8) -> Option<HidKey> {
    (0..8u8).find(|b| mask & (1 << b) != 0).map(|b| HidKey::Keyboard(hidcast_proto::hid::usage::LEFT_CTRL + b))
}

/// [`release_reason`] for a grab that never started because something
/// stayed held down.
pub const PENDING_TIMEOUT: &str = "a key or mouse button stayed down";
/// [`release_reason`] for input devices that could not be taken over.
pub const GRAB_FAILED: &str = "the keyboard and mouse could not be taken over";

/// Plain-language reason, and whether it was automatic (shown as the yellow
/// "auto-released" banner) rather than something the user asked for.
pub fn release_reason(r: ReleaseReason) -> (String, bool) {
    let (text, auto) = match r {
        ReleaseReason::Hotkey | ReleaseReason::Escape => ("hotkey", false),
        ReleaseReason::CommandTimeout => ("hotkey (no command key)", false),
        ReleaseReason::PendingCancelled => ("cancelled before the grab started", false),
        ReleaseReason::PendingTimeout => (PENDING_TIMEOUT, true),
        ReleaseReason::GrabFailed => (GRAB_FAILED, true),
        ReleaseReason::LinkDown => ("the link to the receiver was lost", true),
        ReleaseReason::MaxDuration => ("maximum capture time reached", true),
        ReleaseReason::Forced => ("released by HIDCast (error or shutdown)", true),
        ReleaseReason::CaptureLost => ("the OS turned input capture off", true),
        ReleaseReason::Emergency => ("emergency release (both Shift keys held)", true),
    };
    (text.to_string(), auto)
}

/// Short form for banners ("hold both Shift keys 3 s"). The full sentence
/// is [`Router::emergency_help`].
pub fn emergency_help() -> String {
    "hold both Shift keys 3 s".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_capture::{Output, RouterConfig};

    #[test]
    fn engage_double_tap_and_chord() {
        for hk in [HotkeyConfig::default(), HotkeyConfig::parse("Ctrl+Alt+Space").unwrap()] {
            let (r, out) = Router::new(RouterConfig { hotkey: hk.clone(), defer_grab_until_idle: false, ..Default::default() });
            assert!(engage(&r, &hk), "{hk}");
            assert!(r.is_grabbed());
            let outs: Vec<_> = out.try_iter().collect();
            assert!(outs.contains(&Output::Engaged), "{hk}: {outs:?}");
            // Already grabbed: a second call must not toggle it off.
            assert!(engage(&r, &hk));
            assert!(r.is_grabbed());
        }
    }

    #[test]
    fn reasons() {
        assert!(!release_reason(ReleaseReason::Hotkey).1);
        assert!(release_reason(ReleaseReason::LinkDown).1);
        assert!(release_reason(ReleaseReason::Emergency).1);
        // Both end an attempt the user is still waiting on: they are told.
        assert_eq!(release_reason(ReleaseReason::PendingTimeout), (PENDING_TIMEOUT.to_string(), true));
        assert_eq!(release_reason(ReleaseReason::GrabFailed), (GRAB_FAILED.to_string(), true));
        assert!(!release_reason(ReleaseReason::PendingCancelled).1);
        assert!(Router::emergency_help().contains("both Shift"));
    }
}
