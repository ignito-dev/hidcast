//! The target computer's OS as a controller uses it: the
//! effective OS (the user's per-receiver override, else what the receiver
//! detected) and the command layer's OS-aware chords. Pure functions, shared by the desktop app and the phone.

use hidcast_capture::HidKey;
use hidcast_proto::hid::usage;
pub use hidcast_proto::os_detect::TargetOs;

/// Which kind of keyboard the controller has: decides the key names shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPlatform {
    /// ⌥ Option, ⌘ Command, ⇧, ⌃.
    Mac,
    /// Alt, Win, Shift, Ctrl.
    Other,
}

impl KeyPlatform {
    /// The platform this build runs on: Mac for macOS, Other for the rest.
    /// An iPad with a hardware keyboard chooses for itself.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") { KeyPlatform::Mac } else { KeyPlatform::Other }
    }
}

impl Default for KeyPlatform {
    fn default() -> Self {
        KeyPlatform::current()
    }
}

/// The OS the app acts on: the override, else the detected OS, else Unknown.
pub fn effective_os(override_os: Option<TargetOs>, detected: Option<TargetOs>) -> TargetOs {
    override_os.or(detected).unwrap_or_default()
}

/// Override choices offered in the UI and CLI (`None` = automatic).
pub const OVERRIDE_CHOICES: [Option<TargetOs>; 4] = [None, Some(TargetOs::Windows), Some(TargetOs::MacOs), Some(TargetOs::Linux)];

/// CLI / settings value → override (`auto` = `None`).
pub fn parse_override(s: &str) -> Option<Option<TargetOs>> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" | "automatic" | "detect" => Some(None),
        other => hidcast_macros::parse_os(other).map(Some),
    }
}

/// Short OS name ("Windows", "macOS", "Linux", "iPadOS/iOS", "BIOS/UEFI", "Unknown").
pub fn os_name(os: TargetOs) -> &'static str {
    match os {
        TargetOs::Unknown => "Unknown",
        TargetOs::Windows => "Windows",
        TargetOs::MacOs => "macOS",
        TargetOs::Linux => "Linux",
        TargetOs::Ios => "iPadOS/iOS",
        TargetOs::Bios => "BIOS/UEFI",
    }
}

/// The router emits the command layer's `Del` and `L` as these fixed
/// (Windows) chords; see `hidcast_capture::router`.
fn router_del() -> Vec<HidKey> {
    vec![HidKey::Keyboard(usage::LEFT_CTRL), HidKey::Keyboard(usage::LEFT_ALT), HidKey::Keyboard(usage::DELETE)]
}
fn router_lock() -> Vec<HidKey> {
    vec![HidKey::Keyboard(usage::LEFT_GUI), HidKey::Keyboard(0x0F)]
}

/// A command-layer chord in the target's terms: `Del` → Ctrl+Alt+Del, or
/// Force Quit on a Mac; `L` → that OS's Lock. Other chords pass through.
pub fn command_chord(os: TargetOs, keys: Vec<HidKey>) -> Vec<HidKey> {
    if keys == router_del() {
        hidcast_macros::del_key(os).keys
    } else if keys == router_lock() {
        hidcast_macros::lock_key(os).keys
    } else {
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TargetOs::*;

    #[test]
    fn effective_os_prefers_the_override() {
        assert_eq!(effective_os(None, None), Unknown);
        assert_eq!(effective_os(None, Some(Linux)), Linux);
        assert_eq!(effective_os(Some(Windows), Some(Linux)), Windows);
        assert_eq!(effective_os(Some(MacOs), None), MacOs);
    }

    #[test]
    fn overrides_parse() {
        assert_eq!(parse_override("auto"), Some(None));
        assert_eq!(parse_override("mac"), Some(Some(MacOs)));
        assert_eq!(parse_override("Windows"), Some(Some(Windows)));
        assert_eq!(parse_override("linux"), Some(Some(Linux)));
        assert_eq!(parse_override("beos"), None);
    }

    #[test]
    fn command_layer_chords_follow_the_os() {
        let cad = router_del();
        assert_eq!(command_chord(Windows, cad.clone()), cad);
        assert_eq!(command_chord(Unknown, cad.clone()), cad);
        assert_eq!(command_chord(Linux, cad.clone()), cad);
        assert_eq!(command_chord(MacOs, cad.clone()), hidcast_capture::parse_chord("Alt+Cmd+Esc").unwrap());
        assert_eq!(command_chord(MacOs, router_lock()), hidcast_capture::parse_chord("Ctrl+Cmd+Q").unwrap());
        assert_eq!(command_chord(Linux, router_lock()), router_lock());
        let other = hidcast_capture::parse_chord("Win+R").unwrap();
        assert_eq!(command_chord(MacOs, other.clone()), other);
    }
}
