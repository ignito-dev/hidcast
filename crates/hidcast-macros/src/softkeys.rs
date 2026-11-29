//! Built-in soft keys: chords to send from a button, mostly ones the host OS
//! would otherwise intercept. Each target OS (PLAN.md §6a) has its own set;
//! an unknown target gets the Windows set (the likely industrial-PC case),
//! an iPhone / iPad the Mac set.

use hidcast_capture::HidKey;
use hidcast_proto::os_detect::TargetOs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftKey {
    /// Button text.
    pub label: &'static str,
    /// Panel section; see [`soft_key_groups`].
    pub group: &'static str,
    /// Chord in [`hidcast_capture::parse_chord`] syntax (send with
    /// [`LinkHandle::send_chord`](hidcast_link::LinkHandle::send_chord)).
    pub chord: &'static str,
    /// The keys as the target's keyboard shows them ("Win+L", "⌃⌘Q"), for a
    /// tooltip; empty when the label already says it.
    pub hint: &'static str,
    /// Shown without opening "More keys".
    pub primary: bool,
}

impl SoftKey {
    /// The keys to press. Never fails for the built-in set (tested).
    pub fn keys(&self) -> Vec<HidKey> {
        hidcast_capture::parse_chord(self.chord).unwrap_or_default()
    }
}

/// The soft-key set a target OS uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySet {
    Windows,
    Mac,
    Linux,
    Bios,
}

impl KeySet {
    /// Unknown → Windows (the likely industrial PC), iOS → Mac.
    pub fn for_os(os: TargetOs) -> Self {
        match os {
            TargetOs::Unknown | TargetOs::Windows => KeySet::Windows,
            TargetOs::MacOs | TargetOs::Ios => KeySet::Mac,
            TargetOs::Linux => KeySet::Linux,
            TargetOs::Bios => KeySet::Bios,
        }
    }
}

const fn p(group: &'static str, label: &'static str, chord: &'static str, hint: &'static str) -> SoftKey {
    SoftKey { label, group, chord, hint, primary: true }
}

const fn m(group: &'static str, label: &'static str, chord: &'static str, hint: &'static str) -> SoftKey {
    SoftKey { label, group, chord, hint, primary: false }
}

const SYS: &str = "System";
const BIOS: &str = "BIOS / UEFI";
const FN: &str = "Function";
const VT: &str = "Switch VT";
const PWR: &str = "Power";
const MEDIA: &str = "Media";

static WINDOWS: &[SoftKey] = &[
    p(SYS, "Ctrl+Alt+Del", "Ctrl+Alt+Del", ""),
    p(SYS, "Lock", "Win+L", "Win+L"),
    p(SYS, "Run", "Win+R", "Win+R"),
    p(SYS, "Task Manager", "Ctrl+Shift+Esc", "Ctrl+Shift+Esc"),
    p(SYS, "Alt+Tab", "Alt+Tab", ""),
    m(SYS, "Win", "Win", "Start menu"),
    m(SYS, "Win+D", "Win+D", "Show the desktop"),
    m(SYS, "Win+E", "Win+E", "File Explorer"),
    m(SYS, "Alt+F4", "Alt+F4", "Close the window"),
    m(SYS, "Ctrl+Esc", "Ctrl+Esc", "Start menu"),
    m(SYS, "Print Screen", "PrintScreen", ""),
    m(SYS, "Alt+Print Screen", "Alt+PrintScreen", ""),
    // A PC keyboard has one PrtSc/SysRq key; the target OS reports SysRq
    // when Alt is held.
    m(SYS, "SysRq", "Alt+SysRq", "Alt+SysRq"),
];

static MAC: &[SoftKey] = &[
    p(SYS, "Lock", "Ctrl+Cmd+Q", "⌃⌘Q"),
    p(SYS, "Spotlight", "Cmd+Space", "⌘Space"),
    p(SYS, "Force Quit", "Alt+Cmd+Esc", "⌥⌘Esc"),
    p(SYS, "App switcher", "Cmd+Tab", "⌘Tab"),
    p(SYS, "Screenshot", "Shift+Cmd+4", "⇧⌘4"),
    m(SYS, "Quit app", "Cmd+Q", "⌘Q"),
    m(SYS, "Close window", "Cmd+W", "⌘W"),
    m(SYS, "Mission Control", "Ctrl+Up", "⌃↑"),
    m(SYS, "Whole screen", "Shift+Cmd+3", "⇧⌘3"),
    m(SYS, "Screenshot tools", "Shift+Cmd+5", "⇧⌘5"),
];

static LINUX: &[SoftKey] = &[
    p(SYS, "Lock", "Super+L", "Super+L"),
    p(SYS, "Terminal", "Ctrl+Alt+T", "Ctrl+Alt+T"),
    p(SYS, "Alt+Tab", "Alt+Tab", ""),
    p(SYS, "System Monitor", "Ctrl+Esc", "Ctrl+Esc"),
    m(SYS, "Ctrl+Alt+Del", "Ctrl+Alt+Del", "Log out or restart"),
    m(SYS, "Super", "Super", "Activities"),
    m(SYS, "Alt+F2", "Alt+F2", "Run a command"),
    m(SYS, "Alt+F4", "Alt+F4", "Close the window"),
    m(SYS, "Print Screen", "PrintScreen", ""),
    // Magic SysRq is Alt+SysRq+letter.
    m(SYS, "SysRq", "Alt+SysRq", "Alt+SysRq"),
    m(VT, "Ctrl+Alt+F1", "Ctrl+Alt+F1", ""),
    m(VT, "Ctrl+Alt+F2", "Ctrl+Alt+F2", ""),
    m(VT, "Ctrl+Alt+F3", "Ctrl+Alt+F3", ""),
    m(VT, "Ctrl+Alt+F4", "Ctrl+Alt+F4", ""),
    m(VT, "Ctrl+Alt+F5", "Ctrl+Alt+F5", ""),
    m(VT, "Ctrl+Alt+F6", "Ctrl+Alt+F6", ""),
    m(VT, "Ctrl+Alt+F7", "Ctrl+Alt+F7", ""),
];

static BIOS_KEYS: &[SoftKey] = &[
    p(BIOS, "F2", "F2", "Setup on most PCs"),
    p(BIOS, "Del", "Del", "Setup on many desktops"),
    p(BIOS, "F10", "F10", "Save and exit"),
    p(BIOS, "F12", "F12", "Boot menu"),
    p(BIOS, "Esc", "Esc", ""),
    p(BIOS, "Enter", "Enter", ""),
    p(BIOS, "↑", "Up", "Up"),
    p(BIOS, "↓", "Down", "Down"),
    p(BIOS, "←", "Left", "Left"),
    p(BIOS, "→", "Right", "Right"),
    m(BIOS, "Tab", "Tab", ""),
    m(BIOS, "Space", "Space", ""),
    m(BIOS, "Page Up", "PageUp", ""),
    m(BIOS, "Page Down", "PageDown", ""),
    m(BIOS, "Ctrl+Alt+Del", "Ctrl+Alt+Del", "Restart"),
];

static FUNCTION: &[SoftKey] = &[
    m(FN, "F1", "F1", ""),
    m(FN, "F2", "F2", ""),
    m(FN, "F3", "F3", ""),
    m(FN, "F4", "F4", ""),
    m(FN, "F5", "F5", ""),
    m(FN, "F6", "F6", ""),
    m(FN, "F7", "F7", ""),
    m(FN, "F8", "F8", ""),
    m(FN, "F9", "F9", ""),
    m(FN, "F10", "F10", ""),
    m(FN, "F11", "F11", ""),
    m(FN, "F12", "F12", ""),
    m(FN, "F13", "F13", ""),
    m(FN, "F14", "F14", ""),
    m(FN, "F15", "F15", ""),
    m(FN, "F16", "F16", ""),
    m(FN, "F17", "F17", ""),
    m(FN, "F18", "F18", ""),
    m(FN, "F19", "F19", ""),
    m(FN, "F20", "F20", ""),
    m(FN, "F21", "F21", ""),
    m(FN, "F22", "F22", ""),
    m(FN, "F23", "F23", ""),
    m(FN, "F24", "F24", ""),
];

static POWER_MEDIA: &[SoftKey] = &[
    m(PWR, "Sleep", "Sleep", ""),
    m(PWR, "Power", "Power", ""),
    m(PWR, "Wake", "Wake", ""),
    m(MEDIA, "Vol+", "VolumeUp", ""),
    m(MEDIA, "Vol−", "VolumeDown", ""),
    m(MEDIA, "Mute", "Mute", ""),
    m(MEDIA, "Play/Pause", "PlayPause", ""),
];

/// The soft keys for a target running `os`, grouped (group order as
/// [`soft_key_groups`]); primary keys first within their group.
pub fn soft_keys(os: TargetOs) -> Vec<SoftKey> {
    let own = match KeySet::for_os(os) {
        KeySet::Windows => WINDOWS,
        KeySet::Mac => MAC,
        KeySet::Linux => LINUX,
        KeySet::Bios => BIOS_KEYS,
    };
    let mut v = own.to_vec();
    v.extend_from_slice(FUNCTION);
    if KeySet::for_os(os) != KeySet::Bios {
        v.extend_from_slice(POWER_MEDIA);
    }
    v
}

/// Group names for `os` in display order.
pub fn soft_key_groups(os: TargetOs) -> &'static [&'static str] {
    match KeySet::for_os(os) {
        KeySet::Windows | KeySet::Mac => &[SYS, FN, PWR, MEDIA],
        KeySet::Linux => &[SYS, VT, FN, PWR, MEDIA],
        KeySet::Bios => &[BIOS, FN],
    }
}

/// A command-layer action, in the target's terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandKey {
    /// What it does ("Lock", "Ctrl+Alt+Del", "Force Quit").
    pub label: &'static str,
    pub keys: Vec<HidKey>,
}

fn command(label: &'static str, chord: &str) -> CommandKey {
    CommandKey { label, keys: hidcast_capture::parse_chord(chord).unwrap_or_default() }
}

/// The command layer's `L`: lock the target's screen.
pub fn lock_key(os: TargetOs) -> CommandKey {
    match KeySet::for_os(os) {
        KeySet::Mac => command("Lock", "Ctrl+Cmd+Q"),
        KeySet::Windows | KeySet::Linux | KeySet::Bios => command("Lock", "Win+L"),
    }
}

/// The command layer's `Del`: Ctrl+Alt+Del, except on a Mac (no such
/// thing), where it opens Force Quit (⌥⌘Esc).
pub fn del_key(os: TargetOs) -> CommandKey {
    match KeySet::for_os(os) {
        KeySet::Mac => command("Force Quit", "Alt+Cmd+Esc"),
        KeySet::Windows | KeySet::Linux | KeySet::Bios => command("Ctrl+Alt+Del", "Ctrl+Alt+Del"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_capture::keymap::consumer;
    use hidcast_proto::hid::{system, usage};

    const K: fn(u8) -> HidKey = HidKey::Keyboard;

    fn find(os: TargetOs, l: &str) -> SoftKey {
        *soft_keys(os).iter().find(|s| s.label == l).unwrap_or_else(|| panic!("{os:?}: no {l}"))
    }

    fn primary(os: TargetOs) -> Vec<&'static str> {
        soft_keys(os).iter().filter(|k| k.primary).map(|k| k.label).collect()
    }

    #[test]
    fn every_soft_key_parses_and_groups_are_contiguous() {
        for os in TargetOs::ALL {
            let groups = soft_key_groups(os);
            let mut seen: Vec<&str> = Vec::new();
            let keys = soft_keys(os);
            for s in &keys {
                let k = hidcast_capture::parse_chord(s.chord);
                assert!(k.as_ref().is_some_and(|k| !k.is_empty()), "{s:?}");
                assert_eq!(s.keys(), k.unwrap());
                assert!(groups.contains(&s.group), "{os:?} {s:?}");
                if seen.last() != Some(&s.group) {
                    assert!(!seen.contains(&s.group), "{os:?}: group {} split", s.group);
                    seen.push(s.group);
                }
            }
            assert_eq!(seen, groups, "{os:?}");
            // Labels are unique per set (the GUI keys buttons by label).
            for (i, a) in keys.iter().enumerate() {
                assert!(
                    keys[i + 1..].iter().all(|b| b.label != a.label || b.group != a.group),
                    "{os:?}: duplicate {}",
                    a.label
                );
            }
        }
    }

    #[test]
    fn per_os_sets() {
        use TargetOs::*;
        assert_eq!(primary(Windows), ["Ctrl+Alt+Del", "Lock", "Run", "Task Manager", "Alt+Tab"]);
        assert_eq!(primary(Unknown), primary(Windows));
        assert_eq!(primary(MacOs), ["Lock", "Spotlight", "Force Quit", "App switcher", "Screenshot"]);
        assert_eq!(primary(Ios), primary(MacOs));
        assert_eq!(primary(Linux), ["Lock", "Terminal", "Alt+Tab", "System Monitor"]);
        assert_eq!(primary(Bios), ["F2", "Del", "F10", "F12", "Esc", "Enter", "↑", "↓", "←", "→"]);

        let gui = K(usage::LEFT_GUI);
        let ctrl = K(usage::LEFT_CTRL);
        let alt = K(usage::LEFT_ALT);
        assert_eq!(find(Windows, "Lock").keys(), [gui, K(0x0F)]);
        assert_eq!(find(Windows, "Task Manager").keys(), [ctrl, K(usage::LEFT_SHIFT), K(usage::ESCAPE)]);
        assert_eq!(find(MacOs, "Lock").keys(), [ctrl, gui, K(0x14)]);
        assert_eq!(find(MacOs, "Spotlight").keys(), [gui, K(0x2C)]);
        assert_eq!(find(MacOs, "Force Quit").keys(), [alt, gui, K(usage::ESCAPE)]);
        assert_eq!(find(MacOs, "App switcher").keys(), [gui, K(0x2B)]);
        assert_eq!(find(MacOs, "Screenshot").keys(), [K(usage::LEFT_SHIFT), gui, K(0x21)]);
        assert_eq!(find(Linux, "Lock").keys(), [gui, K(0x0F)]);
        assert_eq!(find(Linux, "Terminal").keys(), [ctrl, alt, K(0x17)]);
        assert_eq!(find(Linux, "Ctrl+Alt+F7").keys(), [ctrl, alt, K(0x40)]);
        assert!(!find(Linux, "Ctrl+Alt+F1").primary, "VT keys sit under More keys");
        assert_eq!(soft_keys(Linux).iter().filter(|s| s.group == VT).count(), 7);
        assert_eq!(find(Bios, "Del").keys(), [K(usage::DELETE)]);
        assert_eq!(find(Bios, "↑").keys(), [K(0x52)]);
        // No Windows keys on a Mac, no VT switching off Linux.
        assert!(soft_keys(MacOs).iter().all(|s| !s.chord.contains("Win") && s.label != "Ctrl+Alt+Del"));
        assert!(soft_keys(Windows).iter().all(|s| s.group != VT));

        assert_eq!(find(Windows, "Sleep").keys(), [HidKey::System(system::SLEEP)]);
        assert_eq!(find(MacOs, "Vol+").keys(), [HidKey::Consumer(consumer::VOLUME_UP)]);
        assert_eq!(find(Windows, "F24").keys(), [K(0x73)]);
        assert_eq!(soft_keys(Windows).iter().filter(|s| s.group == FN).count(), 24);
    }

    #[test]
    fn command_layer_follows_the_os() {
        use TargetOs::*;
        let cad = hidcast_capture::parse_chord("Ctrl+Alt+Del").unwrap();
        for os in [Unknown, Windows, Linux, Bios] {
            assert_eq!(del_key(os), CommandKey { label: "Ctrl+Alt+Del", keys: cad.clone() }, "{os:?}");
            assert_eq!(lock_key(os).keys, hidcast_capture::parse_chord("Win+L").unwrap());
        }
        for os in [MacOs, Ios] {
            assert_eq!(del_key(os).label, "Force Quit");
            assert_eq!(del_key(os).keys, find(MacOs, "Force Quit").keys());
            assert_eq!(lock_key(os).keys, find(MacOs, "Lock").keys());
        }
    }
}
