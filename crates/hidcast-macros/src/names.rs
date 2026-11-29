//! HID key ↔ display name.

use hidcast_capture::HidKey;
use hidcast_capture::keymap::consumer;
use hidcast_proto::hid::{system, usage};

/// Parse a chord such as `"Ctrl+Alt+Del"` (see
/// [`hidcast_capture::parse_key_name`] for the names), with a readable error.
pub fn chord_keys(s: &str) -> Result<Vec<HidKey>, String> {
    if s.trim().is_empty() {
        return Err("empty chord".into());
    }
    s.split('+')
        .map(|part| {
            hidcast_capture::parse_key_name(part).ok_or_else(|| {
                format!("unknown key {:?} in {s:?} (examples: \"Ctrl+Alt+Del\", \"Win+R\", \"F12\", \"VolumeUp\")", part.trim())
            })
        })
        .collect()
}

/// Display name of one key. The result parses back to the same key.
pub fn key_name(k: HidKey) -> String {
    match k {
        HidKey::Keyboard(u) => keyboard_name(u),
        HidKey::Consumer(u) => match u {
            consumer::VOLUME_UP => "VolumeUp".into(),
            consumer::VOLUME_DOWN => "VolumeDown".into(),
            consumer::MUTE => "Mute".into(),
            consumer::PLAY_PAUSE => "PlayPause".into(),
            consumer::NEXT_TRACK => "NextTrack".into(),
            consumer::PREV_TRACK => "PrevTrack".into(),
            consumer::STOP => "Stop".into(),
            u => format!("Consumer(0x{u:04X})"),
        },
        HidKey::System(u) => match u {
            system::POWER_DOWN => "Power".into(),
            system::SLEEP => "Sleep".into(),
            system::WAKE_UP => "Wake".into(),
            u => format!("System(0x{u:02X})"),
        },
    }
}

/// `"Ctrl+Alt+Del"` for a key list.
pub fn chord_name(keys: &[HidKey]) -> String {
    keys.iter().map(|k| key_name(*k)).collect::<Vec<_>>().join("+")
}

fn keyboard_name(u: u8) -> String {
    let s = match u {
        0x04..=0x1D => return char::from(b'A' + (u - 0x04)).to_string(),
        0x1E..=0x26 => return char::from(b'1' + (u - 0x1E)).to_string(),
        0x27 => "0",
        0x3A..=0x45 => return format!("F{}", u - 0x3A + 1),
        0x68..=0x73 => return format!("F{}", u - 0x68 + 13),
        0x59..=0x61 => return format!("KP{}", u - 0x59 + 1),
        0x62 => "KP0",
        usage::LEFT_CTRL => "Ctrl",
        usage::LEFT_SHIFT => "Shift",
        usage::LEFT_ALT => "Alt",
        usage::LEFT_GUI => "Win",
        usage::RIGHT_CTRL => "RCtrl",
        usage::RIGHT_SHIFT => "RShift",
        usage::RIGHT_ALT => "AltGr",
        usage::RIGHT_GUI => "RWin",
        0x28 => "Enter",
        0x29 => "Esc",
        0x2A => "Backspace",
        0x2B => "Tab",
        0x2C => "Space",
        0x2D => "Minus",
        0x2E => "Equal",
        0x39 => "CapsLock",
        0x46 => "PrintScreen",
        0x47 => "ScrollLock",
        0x48 => "Pause",
        0x49 => "Insert",
        0x4A => "Home",
        0x4B => "PageUp",
        0x4C => "Del",
        0x4D => "End",
        0x4E => "PageDown",
        0x4F => "Right",
        0x50 => "Left",
        0x51 => "Down",
        0x52 => "Up",
        0x53 => "NumLock",
        0x65 => "Menu",
        u => return format!("0x{u:02X}"),
    };
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for u in 0x04..=0xE7u8 {
            let k = HidKey::Keyboard(u);
            assert_eq!(hidcast_capture::parse_key_name(&key_name(k)), Some(k), "{u:#x} -> {}", key_name(k));
        }
        for k in [
            HidKey::Consumer(consumer::VOLUME_UP),
            HidKey::Consumer(consumer::MUTE),
            HidKey::Consumer(consumer::PLAY_PAUSE),
            HidKey::System(system::SLEEP),
            HidKey::System(system::POWER_DOWN),
            HidKey::System(system::WAKE_UP),
        ] {
            assert_eq!(hidcast_capture::parse_key_name(&key_name(k)), Some(k), "{}", key_name(k));
        }
    }

    #[test]
    fn chord_errors_name_the_key() {
        let e = chord_keys("Ctrl+Bogus").unwrap_err();
        assert!(e.contains("\"Bogus\""), "{e}");
        assert!(chord_keys("").is_err());
        assert!(chord_keys("Ctrl+").is_err());
        assert_eq!(chord_name(&chord_keys("ctrl+alt+delete").unwrap()), "Ctrl+Alt+Del");
    }
}
