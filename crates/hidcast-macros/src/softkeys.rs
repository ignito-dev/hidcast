//! Built-in soft keys: chords to send from a button, mostly ones the host OS
//! would otherwise intercept.

use hidcast_capture::HidKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftKey {
    /// Button text.
    pub label: &'static str,
    /// Panel section; see [`soft_key_groups`].
    pub group: &'static str,
    /// Chord in [`hidcast_capture::parse_chord`] syntax (send with
    /// [`LinkHandle::send_chord`](hidcast_link::LinkHandle::send_chord)).
    pub chord: &'static str,
}

impl SoftKey {
    /// The keys to press. Never fails for the built-in set (tested).
    pub fn keys(&self) -> Vec<HidKey> {
        hidcast_capture::parse_chord(self.chord).unwrap_or_default()
    }
}

const fn sk(group: &'static str, label: &'static str, chord: &'static str) -> SoftKey {
    SoftKey { label, group, chord }
}

const SYS: &str = "System";
const FN: &str = "Function";
const VT: &str = "Linux VT";
const PWR: &str = "Power";
const MEDIA: &str = "Media";

static GROUPS: [&str; 5] = [SYS, FN, VT, PWR, MEDIA];

static SOFT_KEYS: [SoftKey; 13 + 24 + 7 + 3 + 4] = [
    sk(SYS, "Ctrl+Alt+Del", "Ctrl+Alt+Del"),
    sk(SYS, "Win", "Win"),
    sk(SYS, "Win+L", "Win+L"),
    sk(SYS, "Win+R", "Win+R"),
    sk(SYS, "Win+D", "Win+D"),
    sk(SYS, "Win+E", "Win+E"),
    sk(SYS, "Alt+Tab", "Alt+Tab"),
    sk(SYS, "Alt+F4", "Alt+F4"),
    sk(SYS, "Ctrl+Esc", "Ctrl+Esc"),
    sk(SYS, "Ctrl+Shift+Esc", "Ctrl+Shift+Esc"),
    sk(SYS, "Print Screen", "PrintScreen"),
    sk(SYS, "Alt+Print Screen", "Alt+PrintScreen"),
    // A PC keyboard has one PrtSc/SysRq key; the target OS reports SysRq
    // when Alt is held (Linux magic SysRq = Alt+SysRq+letter).
    sk(SYS, "SysRq", "Alt+SysRq"),
    sk(FN, "F1", "F1"),
    sk(FN, "F2", "F2"),
    sk(FN, "F3", "F3"),
    sk(FN, "F4", "F4"),
    sk(FN, "F5", "F5"),
    sk(FN, "F6", "F6"),
    sk(FN, "F7", "F7"),
    sk(FN, "F8", "F8"),
    sk(FN, "F9", "F9"),
    sk(FN, "F10", "F10"),
    sk(FN, "F11", "F11"),
    sk(FN, "F12", "F12"),
    sk(FN, "F13", "F13"),
    sk(FN, "F14", "F14"),
    sk(FN, "F15", "F15"),
    sk(FN, "F16", "F16"),
    sk(FN, "F17", "F17"),
    sk(FN, "F18", "F18"),
    sk(FN, "F19", "F19"),
    sk(FN, "F20", "F20"),
    sk(FN, "F21", "F21"),
    sk(FN, "F22", "F22"),
    sk(FN, "F23", "F23"),
    sk(FN, "F24", "F24"),
    sk(VT, "Ctrl+Alt+F1", "Ctrl+Alt+F1"),
    sk(VT, "Ctrl+Alt+F2", "Ctrl+Alt+F2"),
    sk(VT, "Ctrl+Alt+F3", "Ctrl+Alt+F3"),
    sk(VT, "Ctrl+Alt+F4", "Ctrl+Alt+F4"),
    sk(VT, "Ctrl+Alt+F5", "Ctrl+Alt+F5"),
    sk(VT, "Ctrl+Alt+F6", "Ctrl+Alt+F6"),
    sk(VT, "Ctrl+Alt+F7", "Ctrl+Alt+F7"),
    sk(PWR, "Sleep", "Sleep"),
    sk(PWR, "Power", "Power"),
    sk(PWR, "Wake", "Wake"),
    sk(MEDIA, "Vol+", "VolumeUp"),
    sk(MEDIA, "Vol−", "VolumeDown"),
    sk(MEDIA, "Mute", "Mute"),
    sk(MEDIA, "Play/Pause", "PlayPause"),
];

/// Every built-in soft key, grouped (group order as [`soft_key_groups`]).
pub fn soft_keys() -> &'static [SoftKey] {
    &SOFT_KEYS
}

/// Group names in display order: System, Function, Linux VT, Power, Media.
pub fn soft_key_groups() -> &'static [&'static str] {
    &GROUPS
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_capture::keymap::consumer;
    use hidcast_proto::hid::{system, usage};

    #[test]
    fn every_soft_key_parses() {
        for s in soft_keys() {
            let k = hidcast_capture::parse_chord(s.chord);
            assert!(k.as_ref().is_some_and(|k| !k.is_empty()), "{s:?}");
            assert_eq!(s.keys(), k.unwrap());
            assert!(GROUPS.contains(&s.group), "{s:?}");
        }
    }

    #[test]
    fn groups_contiguous_and_pages_right() {
        let mut seen: Vec<&str> = Vec::new();
        for s in soft_keys() {
            if seen.last() != Some(&s.group) {
                assert!(!seen.contains(&s.group), "group {} split", s.group);
                seen.push(s.group);
            }
        }
        assert_eq!(seen, GROUPS);
        let find = |l: &str| soft_keys().iter().find(|s| s.label == l).unwrap().keys();
        assert_eq!(find("Sleep"), vec![HidKey::System(system::SLEEP)]);
        assert_eq!(find("Power"), vec![HidKey::System(system::POWER_DOWN)]);
        assert_eq!(find("Wake"), vec![HidKey::System(system::WAKE_UP)]);
        assert_eq!(find("Vol+"), vec![HidKey::Consumer(consumer::VOLUME_UP)]);
        assert_eq!(find("Play/Pause"), vec![HidKey::Consumer(consumer::PLAY_PAUSE)]);
        assert_eq!(find("F24"), vec![HidKey::Keyboard(0x73)]);
        assert_eq!(
            find("Ctrl+Alt+F7"),
            vec![HidKey::Keyboard(usage::LEFT_CTRL), HidKey::Keyboard(usage::LEFT_ALT), HidKey::Keyboard(0x40)]
        );
        assert_eq!(soft_keys().iter().filter(|s| s.group == FN).count(), 24);
        assert_eq!(soft_keys().iter().filter(|s| s.group == VT).count(), 7);
    }
}
