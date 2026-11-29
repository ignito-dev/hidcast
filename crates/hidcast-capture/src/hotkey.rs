//! Hotkey configuration: a double tap of one key (default: Right Alt /
//! Right Option, which every laptop has without Fn) or a chord such as
//! `"Ctrl+Alt+Space"`.

use std::fmt;
use std::str::FromStr;

use hidcast_proto::hid::{modifier as m, usage};

use crate::keymap::{parse_key_name, parse_modifier, HidKey, ModifierName};

/// The key that completes the chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalKey {
    Key(HidKey),
    /// A side-agnostic modifier used as the final key (e.g. `"Ctrl+Shift"`
    /// with Shift last): any key whose modifier bit is in the mask.
    AnyModifier(u8),
}

/// A chord. Modifiers are matched by HID modifier bits, so left/right
/// can be required or either accepted. While matching, *extra* modifiers that
/// aren't part of the chord prevent a match (so Ctrl+Alt+Shift+F12 is not
/// stolen by a Ctrl+Shift+F12 hotkey).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Each entry is one modifier requirement: satisfied if any bit is held.
    pub modifiers: Vec<u8>,
    pub key: FinalKey,
}

/// The grab toggle / command-layer prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyConfig {
    /// Press–release–press–release of `key` with nothing else in between,
    /// both presses short (see [`crate::RouterConfig::tap_max_hold`]), and
    /// the second press starting within `window_ms` of the first.
    DoubleTap { key: HidKey, window_ms: u32 },
    Chord(Chord),
}

pub const DEFAULT_DOUBLE_TAP_WINDOW_MS: u32 = 300;

impl Default for HotkeyConfig {
    /// Double-tap Right Alt (Right Option on macOS), 300 ms.
    fn default() -> Self {
        HotkeyConfig::DoubleTap { key: HidKey::Keyboard(usage::RIGHT_ALT), window_ms: DEFAULT_DOUBLE_TAP_WINDOW_MS }
    }
}

impl HotkeyConfig {
    pub fn parse(s: &str) -> Result<Self, HotkeyParseError> {
        s.parse()
    }

    /// Does this chord hotkey complete on `key` with `held_mods`? Always
    /// false for double-tap hotkeys.
    pub fn chord_matches(&self, key: HidKey, held_mods: u8) -> bool {
        matches!(self, HotkeyConfig::Chord(c) if c.matches(key, held_mods))
    }

    pub fn chord_final_key(&self, key: HidKey) -> bool {
        matches!(self, HotkeyConfig::Chord(c) if c.is_final_key(key))
    }

    pub fn tap_key(&self) -> Option<(HidKey, u32)> {
        match *self {
            HotkeyConfig::DoubleTap { key, window_ms } => Some((key, window_ms)),
            HotkeyConfig::Chord(_) => None,
        }
    }
}

impl FromStr for HotkeyConfig {
    type Err = HotkeyParseError;

    /// `"double-tap RAlt"`, `"doubletap RAlt"`, `"2xRAlt"`, `"2x RAlt"`, or a
    /// chord like `"Ctrl+Alt+Space"`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        let lower = t.to_ascii_lowercase();
        let rest = ["double-tap", "doubletap", "double tap", "2x"]
            .iter()
            .find_map(|p| lower.strip_prefix(p).map(|_| t[p.len()..].trim()));
        if let Some(name) = rest {
            if name.is_empty() {
                return Err(HotkeyParseError::Empty);
            }
            let key = match parse_modifier(&name.to_ascii_lowercase()) {
                Some(ModifierName::Either(_)) => return Err(HotkeyParseError::AmbiguousSide(name.to_string())),
                _ => parse_key_name(name).ok_or_else(|| HotkeyParseError::UnknownKey(name.to_string()))?,
            };
            return Ok(HotkeyConfig::DoubleTap { key, window_ms: DEFAULT_DOUBLE_TAP_WINDOW_MS });
        }
        t.parse::<Chord>().map(HotkeyConfig::Chord)
    }
}

impl fmt::Display for HotkeyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyConfig::DoubleTap { key, .. } => {
                f.write_str("double-tap ")?;
                fmt_key(f, FinalKey::Key(*key))
            }
            HotkeyConfig::Chord(c) => c.fmt(f),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HotkeyParseError {
    #[error("empty hotkey")]
    Empty,
    #[error("unknown key name {0:?}")]
    UnknownKey(String),
    #[error("double-tap needs a side-specific key, e.g. \"RAlt\" rather than {0:?}")]
    AmbiguousSide(String),
    #[error("{0:?} is not a modifier (only the last key of a hotkey may be a non-modifier)")]
    NotAModifier(String),
}

impl FromStr for Chord {
    type Err = HotkeyParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let tokens: Vec<&str> = s.split('+').map(str::trim).collect();
        if tokens.iter().all(|t| t.is_empty()) {
            return Err(HotkeyParseError::Empty);
        }
        let (last, mods) = tokens.split_last().unwrap();
        let mut modifiers = Vec::new();
        for t in mods {
            match parse_modifier(&t.to_ascii_lowercase()) {
                Some(ModifierName::Either(mask) | ModifierName::Exact(mask)) => modifiers.push(mask),
                None => return Err(HotkeyParseError::NotAModifier(t.to_string())),
            }
        }
        let key = match parse_modifier(&last.to_ascii_lowercase()) {
            Some(ModifierName::Either(mask)) => FinalKey::AnyModifier(mask),
            Some(ModifierName::Exact(mask)) => {
                FinalKey::Key(HidKey::Keyboard(usage::LEFT_CTRL + mask.trailing_zeros() as u8))
            }
            None => FinalKey::Key(parse_key_name(last).ok_or_else(|| HotkeyParseError::UnknownKey(last.to_string()))?),
        };
        Ok(Self { modifiers, key })
    }
}

impl Chord {
    pub fn is_final_key(&self, key: HidKey) -> bool {
        match self.key {
            FinalKey::Key(k) => k == key,
            FinalKey::AnyModifier(mask) => key.modifier_bit() & mask != 0,
        }
    }

    /// Does pressing `key` while `held_mods` (physical modifier bits, *not*
    /// including `key` itself) are down complete the chord?
    pub fn matches(&self, key: HidKey, held_mods: u8) -> bool {
        if !self.is_final_key(key) {
            return false;
        }
        let held = held_mods & !key.modifier_bit();
        let allowed = self.modifiers.iter().fold(0u8, |a, &b| a | b);
        self.modifiers.iter().all(|&req| held & req != 0) && held & !allowed == 0
    }
}

fn mask_name(mask: u8) -> &'static str {
    match mask {
        x if x == m::LEFT_CTRL | m::RIGHT_CTRL => "Ctrl",
        x if x == m::LEFT_SHIFT | m::RIGHT_SHIFT => "Shift",
        x if x == m::LEFT_ALT | m::RIGHT_ALT => "Alt",
        x if x == m::LEFT_GUI | m::RIGHT_GUI => "Win",
        m::LEFT_CTRL => "LCtrl",
        m::RIGHT_CTRL => "RCtrl",
        m::LEFT_SHIFT => "LShift",
        m::RIGHT_SHIFT => "RShift",
        m::LEFT_ALT => "LAlt",
        m::RIGHT_ALT => "RAlt",
        m::LEFT_GUI => "LWin",
        m::RIGHT_GUI => "RWin",
        _ => "?",
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &mask in &self.modifiers {
            write!(f, "{}+", mask_name(mask))?;
        }
        fmt_key(f, self.key)
    }
}

fn fmt_key(f: &mut fmt::Formatter<'_>, key: FinalKey) -> fmt::Result {
        match key {
            FinalKey::AnyModifier(mask) => f.write_str(mask_name(mask)),
            FinalKey::Key(k) if k.is_modifier() => f.write_str(mask_name(k.modifier_bit())),
            FinalKey::Key(HidKey::Keyboard(u)) if (0x3A..=0x45).contains(&u) => write!(f, "F{}", u - 0x3A + 1),
            FinalKey::Key(HidKey::Keyboard(u)) if (0x68..=0x73).contains(&u) => write!(f, "F{}", u - 0x68 + 13),
            FinalKey::Key(HidKey::Keyboard(u)) if (0x04..=0x1D).contains(&u) => {
                write!(f, "{}", (b'A' + u - 0x04) as char)
            }
            FinalKey::Key(HidKey::Keyboard(0x2C)) => f.write_str("Space"),
            FinalKey::Key(HidKey::Keyboard(u)) => write!(f, "0x{u:02X}"),
            FinalKey::Key(k) => write!(f, "{k:?}"),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F12: HidKey = HidKey::Keyboard(usage::F12);

    fn chord(s: &str) -> Chord {
        match HotkeyConfig::parse(s).unwrap() {
            HotkeyConfig::Chord(c) => c,
            other => panic!("not a chord: {other:?}"),
        }
    }

    #[test]
    fn default_is_double_tap_right_alt() {
        let h = HotkeyConfig::default();
        assert_eq!(h.tap_key(), Some((HidKey::Keyboard(usage::RIGHT_ALT), 300)));
        assert_eq!(h.to_string(), "double-tap RAlt");
        for s in ["double-tap RAlt", "doubletap ralt", "2xRAlt", "2x RAlt", "Double-Tap AltGr", "2xROption"] {
            assert_eq!(HotkeyConfig::parse(s).unwrap(), h, "{s}");
        }
        assert_eq!(HotkeyConfig::parse("2xAlt"), Err(HotkeyParseError::AmbiguousSide("Alt".into())));
        assert_eq!(HotkeyConfig::parse("2x"), Err(HotkeyParseError::Empty));
        assert!(!h.chord_matches(HidKey::Keyboard(usage::RIGHT_ALT), 0));
    }

    #[test]
    fn ctrl_shift_f12_chord() {
        let h = chord("Ctrl+Shift+F12");
        assert_eq!(h.to_string(), "Ctrl+Shift+F12");
        assert!(h.matches(F12, m::LEFT_CTRL | m::LEFT_SHIFT));
        assert!(h.matches(F12, m::RIGHT_CTRL | m::LEFT_SHIFT));
        assert!(h.matches(F12, m::LEFT_CTRL | m::RIGHT_CTRL | m::RIGHT_SHIFT));
        assert!(!h.matches(F12, m::LEFT_CTRL));
        assert!(!h.matches(F12, m::LEFT_CTRL | m::LEFT_SHIFT | m::LEFT_ALT));
        assert!(!h.matches(HidKey::Keyboard(0x44), m::LEFT_CTRL | m::LEFT_SHIFT));
    }

    #[test]
    fn ctrl_alt_space() {
        let h = HotkeyConfig::parse("Ctrl+Alt+Space").unwrap();
        assert_eq!(h.to_string(), "Ctrl+Alt+Space");
        assert!(h.chord_matches(HidKey::Keyboard(0x2C), m::LEFT_CTRL | m::RIGHT_ALT));
        assert!(!h.chord_matches(HidKey::Keyboard(0x2C), m::LEFT_CTRL));
        assert_eq!(h.tap_key(), None);
    }

    #[test]
    fn side_specific() {
        let h = chord("RCtrl+rshift+Pause");
        assert!(h.matches(HidKey::Keyboard(0x48), m::RIGHT_CTRL | m::RIGHT_SHIFT));
        assert!(!h.matches(HidKey::Keyboard(0x48), m::LEFT_CTRL | m::RIGHT_SHIFT));
        assert_eq!(h.to_string(), "RCtrl+RShift+0x48");
    }

    #[test]
    fn modifier_as_final_key() {
        let h = chord("RCtrl");
        assert!(h.matches(HidKey::Keyboard(usage::RIGHT_CTRL), m::RIGHT_CTRL));
        assert!(!h.matches(HidKey::Keyboard(usage::LEFT_CTRL), 0));
        let h = chord("Ctrl+Shift");
        assert!(h.matches(HidKey::Keyboard(usage::RIGHT_SHIFT), m::LEFT_CTRL | m::RIGHT_SHIFT));
        assert!(!h.matches(HidKey::Keyboard(usage::LEFT_CTRL), m::LEFT_CTRL));
    }

    #[test]
    fn parse_errors() {
        assert_eq!(HotkeyConfig::parse(""), Err(HotkeyParseError::Empty));
        assert!(matches!(HotkeyConfig::parse("A+F12"), Err(HotkeyParseError::NotAModifier(_))));
        assert!(matches!(HotkeyConfig::parse("Ctrl+Nope"), Err(HotkeyParseError::UnknownKey(_))));
        assert_eq!(HotkeyConfig::parse(" ctrl + alt + K ").unwrap().to_string(), "Ctrl+Alt+K");
    }
}
