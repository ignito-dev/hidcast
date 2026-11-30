//! Key names in the platform's words, and the status words of the terminal
//! front-end (`hidcast connect`). No UI toolkit types. The window's wording
//! is in [`super::copy`].

use hidcast_capture::HotkeyConfig;

use super::{Phase, UiState};

/// Which platform's key names to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPlatform {
    /// ⌥ Option, ⌘ Command, ⇧, ⌃.
    Mac,
    /// Alt, Win, Shift, Ctrl.
    Other,
}

impl KeyPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") { KeyPlatform::Mac } else { KeyPlatform::Other }
    }
}

/// One key name in a hotkey string, in the platform's words.
pub fn key_label(token: &str, p: KeyPlatform) -> String {
    let mac = p == KeyPlatform::Mac;
    let s = match (token, mac) {
        ("RAlt", true) => "Right ⌥ Option",
        ("RAlt", false) => "Right Alt",
        ("LAlt", true) => "Left ⌥ Option",
        ("LAlt", false) => "Left Alt",
        ("Alt", true) => "⌥ Option",
        ("RCtrl", true) => "Right ⌃ Control",
        ("RCtrl", false) => "Right Ctrl",
        ("LCtrl", true) => "Left ⌃ Control",
        ("LCtrl", false) => "Left Ctrl",
        ("Ctrl", true) => "⌃ Control",
        ("RShift", true) => "Right ⇧ Shift",
        ("RShift", false) => "Right Shift",
        ("LShift", true) => "Left ⇧ Shift",
        ("LShift", false) => "Left Shift",
        ("Shift", true) => "⇧ Shift",
        ("RWin", true) => "Right ⌘ Command",
        ("RWin", false) => "Right Win",
        ("LWin", true) => "Left ⌘ Command",
        ("LWin", false) => "Left Win",
        ("Win", true) => "⌘ Command",
        (t, _) => t,
    };
    s.to_string()
}

/// "double-tap Right ⌥ Option" / "Ctrl+Alt+Space", from the active hotkey.
pub fn hotkey_text(h: &HotkeyConfig, p: KeyPlatform) -> String {
    let raw = h.to_string();
    let (prefix, chord) = match raw.strip_prefix("double-tap ") {
        Some(rest) => ("double-tap ", rest.to_string()),
        None => ("", raw.clone()),
    };
    let keys: Vec<String> = chord.split('+').map(|t| key_label(t, p)).collect();
    format!("{prefix}{}", keys.join("+"))
}

/// Short form for the overlay.
pub fn hotkey_short(h: &HotkeyConfig, p: KeyPlatform) -> String {
    let t = hotkey_text(h, p);
    if p == KeyPlatform::Mac {
        t.replace(" Option", "").replace(" Control", "").replace(" Command", "").replace(" Shift", "")
    } else {
        t
    }
}

pub(crate) fn cap_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn target(s: &UiState) -> String {
    s.target.as_deref().map(super::copy::target_phrase).unwrap_or_else(|| "the target".into())
}

/// What the terminal front-end prints when the phase changes. `None` while
/// captured: the controller's own `==` notices announce a grab and its end.
pub fn status_text(s: &UiState) -> Option<String> {
    let t = target(s);
    Some(match &s.phase {
        Phase::NoReceivers if s.receivers.is_empty() => "No receiver set up".to_string(),
        Phase::NoReceivers => "Choose a receiver".to_string(),
        Phase::Searching => format!("Searching for {t}…"),
        Phase::Connecting => format!("Connecting to {t}…"),
        Phase::Released => format!("Connected to {t} · released"),
        Phase::Pending => format!("Waiting to control {t}: let go of all keys and mouse buttons"),
        Phase::Captured | Phase::CommandLayer => return None,
        Phase::AutoReleased { reason, .. } => {
            format!("Auto-released: Reason: {reason}. Your keyboard and mouse control THIS computer again.")
        }
    })
}

/// Whether the phase means input goes to the target. Not yet in
/// [`Phase::Pending`]: there it still goes to this computer.
pub fn is_captured(p: &Phase) -> bool {
    matches!(p, Phase::Captured | Phase::CommandLayer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn st(phase: Phase, p: KeyPlatform) -> UiState {
        let h = HotkeyConfig::default();
        UiState {
            phase,
            target: Some("bench-1".into()),
            link_up: true,
            platform: p,
            hotkey_text: hotkey_text(&h, p),
            hotkey_short: hotkey_short(&h, p),
            emergency_text: "hold both Shift keys 3 s".into(),
            ..UiState::default()
        }
    }

    #[test]
    fn key_names_per_platform() {
        let h = HotkeyConfig::default();
        assert_eq!(hotkey_text(&h, KeyPlatform::Mac), "double-tap Right ⌥ Option");
        assert_eq!(hotkey_short(&h, KeyPlatform::Mac), "double-tap Right ⌥");
        assert_eq!(hotkey_text(&h, KeyPlatform::Other), "double-tap Right Alt");
        let c = HotkeyConfig::parse("Ctrl+Alt+Space").unwrap();
        assert_eq!(hotkey_text(&c, KeyPlatform::Other), "Ctrl+Alt+Space");
        assert_eq!(hotkey_text(&c, KeyPlatform::Mac), "⌃ Control+⌥ Option+Space");
    }

    #[test]
    fn status_words() {
        let p = KeyPlatform::Other;
        assert_eq!(status_text(&st(Phase::Released, p)).unwrap(), "Connected to bench-1 · released");
        assert_eq!(status_text(&st(Phase::Searching, p)).unwrap(), "Searching for bench-1…");
        assert_eq!(status_text(&st(Phase::Connecting, p)).unwrap(), "Connecting to bench-1…");
        let a = st(Phase::AutoReleased { reason: "the link to the receiver was lost".into(), until: Instant::now() }, p);
        assert_eq!(
            status_text(&a).unwrap(),
            "Auto-released: Reason: the link to the receiver was lost. Your keyboard and mouse control THIS computer again."
        );
        // A grab and its end are announced by the controller's notices.
        assert_eq!(status_text(&st(Phase::Captured, p)), None);
        assert_eq!(status_text(&st(Phase::CommandLayer, p)), None);
        assert_eq!(
            status_text(&st(Phase::Pending, p)).unwrap(),
            "Waiting to control bench-1: let go of all keys and mouse buttons"
        );
    }

    #[test]
    fn status_without_a_receiver() {
        let mut n = st(Phase::NoReceivers, KeyPlatform::Other);
        n.target = None;
        assert_eq!(status_text(&n).unwrap(), "No receiver set up");
        n.receivers = vec![crate::controller::ReceiverView {
            dev_id: 1,
            name: "bench-1".into(),
            layout: Default::default(),
            rssi: None,
            in_range: false,
            selected: false,
        }];
        assert_eq!(status_text(&n).unwrap(), "Choose a receiver");
    }

    #[test]
    fn captured_phases() {
        assert!(is_captured(&Phase::Captured));
        assert!(is_captured(&Phase::CommandLayer));
        assert!(!is_captured(&Phase::Released));
        assert!(!is_captured(&Phase::Pending), "nothing goes to the target yet");
        assert!(!is_captured(&Phase::AutoReleased { reason: String::new(), until: Instant::now() }));
    }
}
