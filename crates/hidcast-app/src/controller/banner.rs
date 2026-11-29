//! Pure UiState → words and colours mapping (PLAN.md §5c). No UI toolkit
//! types, so every front-end (egui, CLI, later mobile) shows the same text.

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

/// Banner colour family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Grey: searching / connecting / no receiver.
    Neutral,
    /// Blue: connected, input stays here.
    Released,
    /// Orange-red: input goes to the target.
    Captured,
    /// Purple: command layer.
    Command,
    /// Yellow: auto-released.
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Tone {
    /// (background, text).
    pub fn colours(self) -> (Rgb, Rgb) {
        let white = Rgb(255, 255, 255);
        match self {
            Tone::Neutral => (Rgb(96, 100, 108), white),
            Tone::Released => (Rgb(30, 102, 204), white),
            Tone::Captured => (Rgb(222, 72, 22), white),
            Tone::Command => (Rgb(118, 54, 186), white),
            Tone::Warning => (Rgb(246, 200, 40), Rgb(40, 32, 0)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    pub tone: Tone,
    /// Large first line.
    pub headline: String,
    /// One or two sentences under it.
    pub body: String,
    /// Command layer: (key, action).
    pub keys: Vec<(String, String)>,
    /// Always shown (smaller): how to get input back no matter what.
    pub emergency: String,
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

/// Keys accepted in the command layer, for the banner and the overlay.
pub fn command_keys(s: &UiState) -> Vec<(String, String)> {
    let mac = s.platform == KeyPlatform::Mac;
    let mut v = vec![
        (
            if mac { "Del / ⌫" } else { "Del / Backspace" }.to_string(),
            format!("{} on the target", hidcast_macros::del_key(s.effective_os).label),
        ),
        (
            "L".to_string(),
            format!("{} (lock the target)", hidcast_macros::chord_name(&hidcast_macros::lock_key(s.effective_os).keys)),
        ),
        ("1–9".to_string(), "run macro 1–9".to_string()),
        ("Esc".to_string(), "release: input back to THIS computer".to_string()),
    ];
    for m in &s.macros {
        if let Some(n) = m.slot {
            v.push((n.to_string(), format!("macro “{}”", m.name)));
        }
    }
    v
}

fn target(s: &UiState) -> String {
    s.target.as_deref().map(super::copy::target_phrase).unwrap_or_else(|| "the target".into())
}

pub fn banner(s: &UiState) -> Banner {
    let t = target(s);
    let hk = &s.hotkey_short;
    let emergency = format!("Emergency release, always works: {}.", s.emergency_text);
    let (tone, headline, body, keys) = match &s.phase {
        Phase::NoReceivers if s.receivers.is_empty() => (
            Tone::Neutral,
            "No receiver set up".to_string(),
            "Plug a HIDCast receiver into this computer and run `hidcast flash` to provision it. Your keyboard and mouse control THIS computer.".to_string(),
            vec![],
        ),
        Phase::NoReceivers => (
            Tone::Neutral,
            "Choose a receiver".to_string(),
            "Pick the receiver to control below. Your keyboard and mouse control THIS computer.".to_string(),
            vec![],
        ),
        Phase::Searching => (
            Tone::Neutral,
            format!("Searching for {t}…"),
            match &s.link_detail {
                Some(d) => format!("Last attempt: {d}. Your keyboard and mouse control THIS computer."),
                None => "Is the receiver plugged in and in range? Your keyboard and mouse control THIS computer.".into(),
            },
            vec![],
        ),
        Phase::Connecting => (
            Tone::Neutral,
            format!("Connecting to {t}…"),
            "Your keyboard and mouse control THIS computer.".to_string(),
            vec![],
        ),
        Phase::Released => (
            Tone::Released,
            format!("Connected to {t} · released"),
            format!("Your keyboard and mouse control THIS computer. {} to control {t}.", cap_first(hk)),
            vec![],
        ),
        Phase::Captured => (
            Tone::Captured,
            format!("CAPTURED: controlling {t}"),
            {
                let mut b = format!(
                    "Your keyboard and mouse are going to {t}. To get them back: {hk}, then Esc. Emergency: {}.",
                    s.emergency_text
                );
                if !s.link_up {
                    b.push_str(" The link is down: input is dropped, and releases in 2 s unless it reconnects.");
                }
                b
            },
            vec![],
        ),
        Phase::CommandLayer => (
            Tone::Command,
            "Command layer: press one key".to_string(),
            format!("Still captured by {t}. The next key is a command (1.5 s, then it releases):"),
            command_keys(s),
        ),
        Phase::AutoReleased { reason, .. } => (
            Tone::Warning,
            "Auto-released".to_string(),
            format!("Reason: {reason}. Your keyboard and mouse control THIS computer again."),
            vec![],
        ),
    };
    // The captured body already says it.
    let emergency = if s.phase == Phase::Captured { String::new() } else { emergency };
    Banner { tone, headline, body, keys, emergency }
}

/// Window title, e.g. "HIDCast — CAPTURED (bench-1)".
pub fn window_title(s: &UiState) -> String {
    let t = s.target.as_deref().unwrap_or("no receiver");
    let what = match &s.phase {
        Phase::NoReceivers => return "HIDCast — no receiver".into(),
        Phase::Searching => "searching",
        Phase::Connecting => "connecting",
        Phase::Released => "released",
        Phase::Captured => "CAPTURED",
        Phase::CommandLayer => "COMMAND LAYER",
        Phase::AutoReleased { .. } => "auto-released",
    };
    format!("HIDCast — {what} ({t})")
}

/// Text for the always-on-top overlay; `None` = no overlay.
pub fn overlay_text(s: &UiState) -> Option<String> {
    let t = target(s);
    let shift = if s.platform == KeyPlatform::Mac { "⇧" } else { "Shift" };
    match s.phase {
        Phase::Captured => Some(format!(
            "● Controlling {t} · {} to return · hold both {shift} 3 s = emergency",
            s.hotkey_short
        )),
        Phase::CommandLayer => {
            let keys: Vec<String> = command_keys(s).into_iter().take(4).map(|(k, a)| format!("{k} {a}")).collect();
            Some(format!("● {t} · COMMAND: {}", keys.join(" · ")))
        }
        _ => None,
    }
}

/// Whether the phase means input goes to the target.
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
    fn released_banner() {
        let b = banner(&st(Phase::Released, KeyPlatform::Mac));
        assert_eq!(b.tone, Tone::Released);
        assert_eq!(
            b.body,
            "Your keyboard and mouse control THIS computer. Double-tap Right ⌥ to control bench-1."
        );
        let b = banner(&st(Phase::Released, KeyPlatform::Other));
        assert!(b.body.ends_with("Double-tap Right Alt to control bench-1."), "{}", b.body);
        assert!(b.emergency.contains("both Shift"));
    }

    #[test]
    fn captured_banner_and_overlay() {
        let s = st(Phase::Captured, KeyPlatform::Mac);
        let b = banner(&s);
        assert_eq!(b.tone, Tone::Captured);
        assert!(b.headline.contains("CAPTURED"));
        assert_eq!(
            b.body,
            "Your keyboard and mouse are going to bench-1. To get them back: double-tap Right ⌥, then Esc. \
             Emergency: hold both Shift keys 3 s."
        );
        assert_eq!(
            overlay_text(&s).unwrap(),
            "● Controlling bench-1 · double-tap Right ⌥ to return · hold both ⇧ 3 s = emergency"
        );
        assert_eq!(window_title(&s), "HIDCast — CAPTURED (bench-1)");
        let mut down = s.clone();
        down.link_up = false;
        assert!(banner(&down).body.contains("link is down"));
        assert!(b.emergency.is_empty(), "not repeated under the body");
    }

    #[test]
    fn other_phases() {
        let p = KeyPlatform::Other;
        let c = st(Phase::CommandLayer, p);
        let b = banner(&c);
        assert_eq!(b.tone, Tone::Command);
        let keys: Vec<_> = b.keys.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["Del / Backspace", "L", "1–9", "Esc"]);
        assert!(overlay_text(&c).unwrap().contains("COMMAND"));

        let a = st(Phase::AutoReleased { reason: "the link to the receiver was lost".into(), until: Instant::now() }, p);
        let b = banner(&a);
        assert_eq!(b.tone, Tone::Warning);
        assert!(b.body.contains("the link to the receiver was lost"));
        assert!(overlay_text(&a).is_none());

        assert_eq!(banner(&st(Phase::Searching, p)).tone, Tone::Neutral);
        assert!(banner(&st(Phase::Searching, p)).headline.starts_with("Searching for bench-1"));
        assert_eq!(banner(&st(Phase::Connecting, p)).tone, Tone::Neutral);
        let mut n = st(Phase::NoReceivers, p);
        n.target = None;
        assert_eq!(banner(&n).headline, "No receiver set up");
        assert!(overlay_text(&st(Phase::Released, p)).is_none());
        assert_eq!(window_title(&st(Phase::Released, p)), "HIDCast — released (bench-1)");
    }

    #[test]
    fn colours_distinct() {
        let all = [Tone::Neutral, Tone::Released, Tone::Captured, Tone::Command, Tone::Warning];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.colours().0, b.colours().0);
            }
        }
    }
}
