//! The target computer's OS (PLAN.md §6a) as a controller uses it: the
//! effective OS (the user's per-receiver override, else what the receiver
//! detected), the Cmd↔Ctrl swap policy, and the command layer's OS-aware
//! chords. Pure functions, shared by the desktop app and the phone.

use hidcast_capture::HidKey;
use hidcast_proto::hid::usage;
pub use hidcast_proto::os_detect::TargetOs;

/// Which kind of keyboard the controller has: decides the key names shown
/// and the automatic Cmd↔Ctrl swap.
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

/// The per-receiver "Swap ⌘ and Ctrl" setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SwapSetting {
    /// On when this computer is a Mac and the target runs Windows or Linux.
    #[default]
    Auto,
    On,
    Off,
}

impl SwapSetting {
    pub const ALL: [SwapSetting; 3] = [SwapSetting::Auto, SwapSetting::On, SwapSetting::Off];

    /// Stored form: `None` = automatic.
    pub fn to_stored(self) -> Option<bool> {
        match self {
            SwapSetting::Auto => None,
            SwapSetting::On => Some(true),
            SwapSetting::Off => Some(false),
        }
    }

    pub fn from_stored(v: Option<bool>) -> Self {
        match v {
            None => SwapSetting::Auto,
            Some(true) => SwapSetting::On,
            Some(false) => SwapSetting::Off,
        }
    }

    /// CLI: `auto`, `on`, `off`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "automatic" => Some(SwapSetting::Auto),
            "on" | "yes" | "true" => Some(SwapSetting::On),
            "off" | "no" | "false" => Some(SwapSetting::Off),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            SwapSetting::Auto => "auto",
            SwapSetting::On => "on",
            SwapSetting::Off => "off",
        }
    }
}

/// The OS the app acts on: the override, else the detected OS, else Unknown.
pub fn effective_os(override_os: Option<TargetOs>, detected: Option<TargetOs>) -> TargetOs {
    override_os.or(detected).unwrap_or_default()
}

/// The automatic swap: a Mac controlling a Windows or Linux PC, so ⌘C sends
/// Ctrl+C. Off for everything else (Mac → Mac, PC → anything, unknown or
/// BIOS targets).
pub fn swap_default(host: KeyPlatform, target: TargetOs) -> bool {
    host == KeyPlatform::Mac && matches!(target, TargetOs::Windows | TargetOs::Linux)
}

/// Whether the swap applies to forwarded keyboard input right now.
pub fn swap_active(setting: SwapSetting, host: KeyPlatform, target: TargetOs) -> bool {
    match setting {
        SwapSetting::Auto => swap_default(host, target),
        SwapSetting::On => true,
        SwapSetting::Off => false,
    }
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

/// Short OS name ("Windows", "macOS", "Linux", "iOS", "BIOS/UEFI").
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
    use KeyPlatform::{Mac, Other};
    use TargetOs::*;

    #[test]
    fn effective_os_prefers_the_override() {
        assert_eq!(effective_os(None, None), Unknown);
        assert_eq!(effective_os(None, Some(Linux)), Linux);
        assert_eq!(effective_os(Some(Windows), Some(Linux)), Windows);
        assert_eq!(effective_os(Some(MacOs), None), MacOs);
    }

    #[test]
    fn swap_defaults_per_host_and_target() {
        for t in TargetOs::ALL {
            assert_eq!(swap_default(Mac, t), matches!(t, Windows | Linux), "Mac → {t:?}");
            assert!(!swap_default(Other, t), "PC → {t:?}");
            assert!(swap_active(SwapSetting::On, Other, t));
            assert!(!swap_active(SwapSetting::Off, Mac, t));
            assert_eq!(swap_active(SwapSetting::Auto, Mac, t), swap_default(Mac, t));
        }
        for s in SwapSetting::ALL {
            assert_eq!(SwapSetting::from_stored(s.to_stored()), s);
            assert_eq!(SwapSetting::parse(s.id()), Some(s));
        }
        assert_eq!(SwapSetting::parse("maybe"), None);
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
