//! Host keyboard/mouse capture for HIDCast.
//!
//! - [`keymap`]: OS key codes → USB HID usages.
//! - [`layout`]: character → keystroke tables for typing text on the target.
//! - [`hotkey`]: configurable toggle chord (`"Ctrl+Shift+F12"`).
//! - [`touchpad`]: two-finger scrolling from raw touchpad contacts (used
//!   by the Windows backend, whose hooks never see a touchpad scroll).
//! - [`router`]: the OS-independent brain ([`Router`]), which implements
//!   [`EventSink`]: decides pass/swallow per event, tracks grab state, runs
//!   the command layer and emits [`Output`]s for the link layer.
//! - Backends (one per OS) behind [`CaptureBackend`]; get one with
//!   [`default_backend`].
//!
//! Wiring:
//! ```no_run
//! use hidcast_capture::*;
//! let (router, outputs) = Router::new(RouterConfig::default());
//! let mouse = router.mouse();
//! let mut backend = default_backend();
//! backend.start(router.clone()).unwrap();
//! for o in outputs {
//!     match o {
//!         Output::Engaged => backend.set_grab(true).unwrap(),
//!         Output::Released(_) => backend.set_grab(false).unwrap(),
//!         Output::MouseDirty => while let Some(_report) = mouse.take() { /* send */ },
//!         _ => { /* forward to link */ }
//!     }
//! }
//! ```

use std::sync::Arc;

pub mod hotkey;
pub mod keymap;
pub mod layout;
pub mod router;
pub mod touchpad;

mod backend;

pub use hotkey::{Chord, FinalKey, HotkeyConfig, HotkeyParseError};
pub use keymap::{chord_hold_ms, parse_chord, parse_key_name, HidKey, OsKey, CAPS_LOCK_MIN_HOLD_MS};
pub use router::{BOTH_SHIFTS_HOLD, Command, Mode, MouseHandle, Output, ReleaseReason, Router, RouterConfig};

#[cfg(target_os = "macos")]
pub use backend::macos::{MacPermissions, check_permissions as mac_permissions, request_permissions as mac_request_permissions};

/// One input event from an OS backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawEvent {
    /// `repeat` is the OS autorepeat flag where available; the router also
    /// treats a key-down for an already-held key as a repeat.
    Key { code: OsKey, down: bool, repeat: bool },
    /// Relative, unaccelerated where the OS allows.
    MouseMove { dx: i32, dy: i32 },
    /// `button` is a [`hidcast_proto::hid::button`] mask bit.
    MouseButton { button: u8, down: bool },
    /// 1/120-detent units. `v120` > 0 = away from the user (scroll up),
    /// `h120` > 0 = right.
    Scroll { v120: i32, h120: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Let the local OS see the event.
    Pass,
    /// Suppress it locally (it went, or would go, to the target).
    Swallow,
}

/// Receives events synchronously from the OS hook thread. Implementations
/// must be fast and never block (Windows unhooks slow LL hooks; macOS
/// disables slow taps).
pub trait EventSink: Send + Sync {
    fn on_event(&self, ev: RawEvent) -> Verdict;

    /// Whether input should currently be grabbed. Backends whose grab is
    /// device-level (evdev EVIOCGRAB) poll this after every event.
    fn wants_grab(&self) -> bool {
        false
    }

    /// The backend lost its hook/tap (disabled by the OS or user). The sink
    /// should release any grab.
    fn on_capture_lost(&self) {}

    /// The backend could not take the input devices over, so local input
    /// would also reach this computer. The sink should release the grab:
    /// the user must not be told that their input is captured when it is not.
    fn on_grab_failed(&self) {}
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("capture not supported: {0}")]
    Unsupported(String),
    #[error("capture already started")]
    AlreadyStarted,
    #[error("capture not started")]
    NotStarted,
    #[error("OS error: {0}")]
    Os(String),
}

pub type Result<T, E = CaptureError> = std::result::Result<T, E>;

/// A per-OS input capture implementation.
///
/// Contract: `start` installs hooks on a backend-owned thread and feeds every
/// event to the sink, honouring its verdict. `set_grab(true)` does whatever
/// else the OS needs to hand input to the target (macOS: freeze + hide the
/// cursor; Linux: EVIOCGRAB); call it on [`Output::Engaged`] and
/// `set_grab(false)` on [`Output::Released`]. Both are idempotent. `stop`
/// removes all hooks, ungrabs, and joins the thread.
pub trait CaptureBackend: Send {
    fn name(&self) -> &'static str;
    fn start(&mut self, sink: Arc<dyn EventSink>) -> Result<()>;
    fn set_grab(&mut self, grab: bool) -> Result<()>;
    fn stop(&mut self);
}

/// The capture backend for this OS.
pub fn default_backend() -> Box<dyn CaptureBackend> {
    backend::default_backend()
}

/// Check (without prompting) that the process may capture input. On macOS
/// this needs Input Monitoring and Accessibility; on Linux read access to
/// `/dev/input/event*`; on Windows nothing.
pub fn check_permissions() -> Result<()> {
    backend::check_permissions()
}

/// macOS Secure Event Input (password fields, some terminals) blocks event
/// taps from seeing keystrokes. Always `false` on other OSes.
pub fn secure_input_active() -> bool {
    backend::secure_input_active()
}
