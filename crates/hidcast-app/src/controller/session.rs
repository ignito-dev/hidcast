//! What the OS says about the user's session on this computer: locked,
//! switched away from, or about to sleep.
//!
//! Why the controller needs it: while input is captured, this computer sees
//! no keyboard or mouse activity, so its idle timer runs and the screen
//! locks in the middle of work on the target. The lock screen then covers
//! the window, and a password typed "into the lock screen" would go to the
//! target. And a capture backend that reads the devices directly (Linux
//! evdev) still sees the hotkey on a locked screen or from another user's
//! session, so anyone at the keyboard could take control of the target.
//!
//! The controller therefore returns control as soon as the session is no
//! longer the user's to type in, and refuses to take it until it is again.
//! It never takes control back on its own.
//!
//! The source is injected ([`super::Deps::session`]) and platform-neutral.
//! A source for another OS only has to send [`SessionEvent`]s.

use tokio::sync::mpsc;

/// One change in the session's state. A source reports the state it finds
/// at start as events too (the app can be started in a locked session);
/// until it says otherwise the session counts as unlocked, active and awake.
// Only Linux has a source that sends these so far (see
// `control::desktop_session`); elsewhere just the tests do.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// The screen is locked, or a screen saver covers it.
    Locked,
    Unlocked,
    /// The session is no longer the one in front: another user's session
    /// or another virtual terminal is.
    Inactive,
    Active,
    /// The computer is about to sleep.
    PreparingForSleep,
    Resumed,
}

/// Where [`SessionEvent`]s come from.
pub trait SessionSource: Send + Sync + 'static {
    /// Start watching. Called once, on the controller's tokio runtime (so
    /// the source may spawn tasks on it), and must not block. A source
    /// that can't watch anything just sends nothing.
    fn watch(&self) -> mpsc::UnboundedReceiver<SessionEvent>;
}

/// A [`SessionSource`] that never reports anything: for the platforms
/// without a watcher, and for tests.
// Linux has a real source, which leaves this one to the tests there.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub struct NoSessionEvents;

impl SessionSource for NoSessionEvents {
    fn watch(&self) -> mpsc::UnboundedReceiver<SessionEvent> {
        mpsc::unbounded_channel().1
    }
}

/// Why the session is not the user's to type in right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Away {
    Locked,
    Inactive,
    Sleeping,
}

/// The session as the events so far describe it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionState {
    locked: bool,
    inactive: bool,
    sleeping: bool,
}

impl SessionState {
    pub fn apply(&mut self, e: SessionEvent) {
        match e {
            SessionEvent::Locked => self.locked = true,
            SessionEvent::Unlocked => self.locked = false,
            SessionEvent::Inactive => self.inactive = true,
            SessionEvent::Active => self.inactive = false,
            SessionEvent::PreparingForSleep => self.sleeping = true,
            SessionEvent::Resumed => self.sleeping = false,
        }
    }

    /// `None`: the user can be at the keyboard. Each condition has to end
    /// by itself: waking up does not unlock, and unlocking a session that
    /// someone switched away from does not bring it to the front.
    pub fn away(&self) -> Option<Away> {
        if self.locked {
            Some(Away::Locked)
        } else if self.inactive {
            Some(Away::Inactive)
        } else if self.sleeping {
            Some(Away::Sleeping)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionEvent::*;

    fn after(events: &[SessionEvent]) -> Option<Away> {
        let mut s = SessionState::default();
        for &e in events {
            s.apply(e);
        }
        s.away()
    }

    #[test]
    fn starts_present_and_follows_each_pair() {
        assert_eq!(after(&[]), None);
        assert_eq!(after(&[Locked]), Some(Away::Locked));
        assert_eq!(after(&[Locked, Unlocked]), None);
        assert_eq!(after(&[Inactive]), Some(Away::Inactive));
        assert_eq!(after(&[Inactive, Active]), None);
        assert_eq!(after(&[PreparingForSleep]), Some(Away::Sleeping));
        assert_eq!(after(&[PreparingForSleep, Resumed]), None);
        // Repeats change nothing.
        assert_eq!(after(&[Locked, Locked, Unlocked]), None);
        assert_eq!(after(&[Unlocked, Active, Resumed]), None);
    }

    #[test]
    fn every_condition_has_to_end() {
        // Lid closed: sleep and lock together. Waking up is not unlocking.
        assert_eq!(after(&[PreparingForSleep, Locked, Resumed]), Some(Away::Locked));
        assert_eq!(after(&[PreparingForSleep, Locked, Resumed, Unlocked]), None);
        // Unlocked in the background (another user is in front).
        assert_eq!(after(&[Locked, Inactive, Unlocked]), Some(Away::Inactive));
        assert_eq!(after(&[Locked, Inactive, Unlocked, Active]), None);
        assert_eq!(after(&[Inactive, PreparingForSleep, Active]), Some(Away::Sleeping));
    }

    #[test]
    fn no_events_source_stays_silent() {
        let mut rx = NoSessionEvents.watch();
        assert!(rx.try_recv().is_err());
    }
}
