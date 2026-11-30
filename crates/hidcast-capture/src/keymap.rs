//! OS key codes → USB HID usages.
//!
//! The heavy lifting is done by the `keycode` crate (Chromium's
//! `keycode_converter_data.inc` table), which covers Windows scancodes
//! (with the `0xE0xx` extended prefix), macOS virtual keycodes and Linux evdev
//! codes. On top of that we:
//! - work out which HID usage page an entry belongs to (the crate drops it),
//! - move the keyboard-page volume keys (0x7F–0x81) to the Consumer page,
//!   which is what every OS actually honours,
//! - provide small tables for keys that arrive outside the scancode path
//!   (macOS `NSSystemDefined` media keys, Windows media VKs with no scancode).

use hidcast_proto::hid::{system, usage};
use keycode::{KeyMap, KeyMapping};

/// A key as reported by the OS backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OsKey {
    /// Windows set-1 scancode, `| 0xE000` when `LLKHF_EXTENDED`.
    Win(u16),
    /// macOS virtual keycode (`kVK_*`).
    Mac(u16),
    /// Linux evdev `KEY_*` code.
    Evdev(u16),
    /// Already translated by the backend (e.g. macOS media keys).
    Hid(HidKey),
}

/// A key on one of the three HID interfaces the dongle exposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HidKey {
    /// Keyboard/Keypad page (0x07) usage, modifiers included (0xE0–0xE7).
    Keyboard(u8),
    /// Consumer page (0x0C) usage.
    Consumer(u16),
    /// Generic Desktop page System Control usage (0x81 power, 0x82 sleep, …).
    System(u8),
}

impl HidKey {
    pub fn is_modifier(self) -> bool {
        matches!(self, HidKey::Keyboard(u) if hidcast_proto::hid::is_modifier(u))
    }

    /// Modifier bit (boot report byte 0) for a modifier usage, else 0.
    pub fn modifier_bit(self) -> u8 {
        match self {
            HidKey::Keyboard(u) if hidcast_proto::hid::is_modifier(u) => 1 << (u - usage::LEFT_CTRL),
            _ => 0,
        }
    }
}

/// HID usage of Caps Lock.
pub const CAPS_LOCK: u8 = 0x39;

/// macOS ignores a Caps Lock press shorter than about 80 ms (so a brush of
/// the key doesn't toggle it), and a sent chord is normally held for only
/// 30 ms. Chords with Caps Lock are held at least this long.
pub const CAPS_LOCK_MIN_HOLD_MS: u64 = 150;

/// How long to hold `keys` as a chord: `base_ms`, or longer for Caps Lock
/// (see [`CAPS_LOCK_MIN_HOLD_MS`]).
pub fn chord_hold_ms(keys: &[HidKey], base_ms: u64) -> u64 {
    if keys.contains(&HidKey::Keyboard(CAPS_LOCK)) {
        base_ms.max(CAPS_LOCK_MIN_HOLD_MS)
    } else {
        base_ms
    }
}

/// Scancode Windows synthesises as a fake Left Ctrl in front of AltGr (Right
/// Alt) on layouts that have AltGr. Never part of a chord, never forwarded.
pub const WIN_ALTGR_FAKE_LCTRL: u16 = 0x021D;

/// The [`OsKey::Win`] code of a key from Windows' low-level keyboard hook:
/// its scancode, plus `0xE000` when the hook flags the key as extended.
///
/// The hook flags Right Shift as extended, although its scancode (0x36) has
/// no E0 prefix. Taken as it comes, that is `0xE036`, which is no key: Right
/// Shift then reached neither the target nor the both-Shifts emergency
/// release. So the flag is dropped for that scancode.
pub fn win_ll_code(scan: u8, extended: bool) -> u16 {
    const RIGHT_SHIFT: u8 = 0x36;
    let extended = extended && scan != RIGHT_SHIFT;
    scan as u16 | if extended { 0xE000 } else { 0 }
}

impl OsKey {
    /// True for the fake LCtrl Windows injects with AltGr.
    pub fn is_altgr_fake_ctrl(self) -> bool {
        self == OsKey::Win(WIN_ALTGR_FAKE_LCTRL)
    }

    /// Translate to a HID usage, or `None` if the key has no HID equivalent.
    pub fn to_hid(self) -> Option<HidKey> {
        let mapping = match self {
            OsKey::Hid(h) => return Some(h),
            OsKey::Win(0) | OsKey::Evdev(0) | OsKey::Mac(0xFFFF) => return None,
            OsKey::Win(c) if c == WIN_ALTGR_FAKE_LCTRL => return None,
            OsKey::Win(c) => KeyMapping::Win(c),
            OsKey::Mac(c) => KeyMapping::Mac(c),
            OsKey::Evdev(c) => KeyMapping::Evdev(c),
        };
        let km = KeyMap::from_key_mapping(mapping).ok()?;
        keymap_to_hid(&km)
    }
}

fn keymap_to_hid(km: &KeyMap) -> Option<HidKey> {
    let on_page = |page: u16| KeyMap::from_usb_code(page, km.usb).map(|k| k.id == km.id).unwrap_or(false);
    if on_page(0x07) {
        let u = u8::try_from(km.usb).ok()?;
        return Some(match u {
            // Reserved / error codes are not keys.
            0x00..=0x03 => return None,
            // Keyboard-page volume keys: move to Consumer (widely supported).
            0x7F => HidKey::Consumer(consumer::MUTE),
            0x80 => HidKey::Consumer(consumer::VOLUME_UP),
            0x81 => HidKey::Consumer(consumer::VOLUME_DOWN),
            // Keyboard "Power" → System Control power down.
            0x66 => HidKey::System(system::POWER_DOWN),
            u => HidKey::Keyboard(u),
        });
    }
    if on_page(0x0C) {
        return Some(HidKey::Consumer(km.usb));
    }
    if on_page(0x01) {
        return u8::try_from(km.usb).ok().map(HidKey::System);
    }
    None
}

/// Consumer page usages we produce.
pub mod consumer {
    pub const BRIGHTNESS_UP: u16 = 0x006F;
    pub const BRIGHTNESS_DOWN: u16 = 0x0070;
    pub const FAST_FORWARD: u16 = 0x00B3;
    pub const REWIND: u16 = 0x00B4;
    pub const NEXT_TRACK: u16 = 0x00B5;
    pub const PREV_TRACK: u16 = 0x00B6;
    pub const STOP: u16 = 0x00B7;
    pub const EJECT: u16 = 0x00B8;
    pub const PLAY_PAUSE: u16 = 0x00CD;
    pub const MUTE: u16 = 0x00E2;
    pub const VOLUME_UP: u16 = 0x00E9;
    pub const VOLUME_DOWN: u16 = 0x00EA;
}

/// macOS `NSSystemDefined` (type 14, subtype 8) aux key `NX_KEYTYPE_*` → HID.
pub fn mac_nx_keytype_to_hid(nx: u32) -> Option<HidKey> {
    use consumer::*;
    Some(match nx {
        0 => HidKey::Consumer(VOLUME_UP),
        1 => HidKey::Consumer(VOLUME_DOWN),
        2 => HidKey::Consumer(BRIGHTNESS_UP),
        3 => HidKey::Consumer(BRIGHTNESS_DOWN),
        7 => HidKey::Consumer(MUTE),
        14 => HidKey::Consumer(EJECT),
        16 => HidKey::Consumer(PLAY_PAUSE),
        17 => HidKey::Consumer(NEXT_TRACK),
        18 => HidKey::Consumer(PREV_TRACK),
        19 => HidKey::Consumer(FAST_FORWARD),
        20 => HidKey::Consumer(REWIND),
        _ => return None,
    })
}

/// Windows virtual-key fallback for media keys that arrive with scancode 0.
pub fn win_media_vk_to_hid(vk: u32) -> Option<HidKey> {
    use consumer::*;
    Some(HidKey::Consumer(match vk {
        0xAD => MUTE,
        0xAE => VOLUME_DOWN,
        0xAF => VOLUME_UP,
        0xB0 => NEXT_TRACK,
        0xB1 => PREV_TRACK,
        0xB2 => STOP,
        0xB3 => PLAY_PAUSE,
        _ => return None,
    }))
}

/// Parse a single key name as used in hotkey / chord strings.
///
/// Accepts friendly names (`A`, `5`, `F12`, `Esc`, `Del`, `Space`, `Up`,
/// `PageDown`, `PrintScreen`, `KP1`, …), modifier names with side (`LCtrl`,
/// `RAlt`, `AltGr`, `LWin`/`LCmd`/`LSuper`, …), any W3C `KeyboardEvent.code`
/// (`KeyA`, `Digit1`, `Numpad5`, `MediaPlayPause`), or a raw keyboard-page
/// usage as `0x45`. Side-agnostic modifiers (`Ctrl`) resolve to the left key.
pub fn parse_key_name(name: &str) -> Option<HidKey> {
    let n = name.trim();
    if n.is_empty() {
        return None;
    }
    let lower = n.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix("0x") {
        return u8::from_str_radix(hex, 16).ok().map(HidKey::Keyboard);
    }
    if let Some(m) = parse_modifier(&lower) {
        return Some(HidKey::Keyboard(match m {
            ModifierName::Either(mask) | ModifierName::Exact(mask) => usage::LEFT_CTRL + mask.trailing_zeros() as u8,
        }));
    }
    let k = |u: u8| Some(HidKey::Keyboard(u));
    let b = lower.as_bytes();
    if b.len() == 1 {
        let c = b[0];
        if c.is_ascii_lowercase() {
            return k(0x04 + (c - b'a'));
        }
        if (b'1'..=b'9').contains(&c) {
            return k(0x1E + (c - b'1'));
        }
        if c == b'0' {
            return k(0x27);
        }
    }
    if let Some(num) = lower.strip_prefix('f').and_then(|s| s.parse::<u8>().ok()) {
        return match num {
            1..=12 => k(0x3A + num - 1),
            13..=24 => k(0x68 + num - 13),
            _ => None,
        };
    }
    for prefix in ["kp", "num", "numpad"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && let Ok(d) = rest.parse::<u8>() {
                return match d {
                    0 => k(0x62),
                    1..=9 => k(0x59 + d - 1),
                    _ => None,
                };
            }
    }
    let named = match lower.as_str() {
        "esc" | "escape" => usage::ESCAPE,
        "del" | "delete" => usage::DELETE,
        "enter" | "return" => 0x28,
        "backspace" | "bksp" => 0x2A,
        "tab" => 0x2B,
        "space" | "spacebar" => 0x2C,
        "minus" => 0x2D,
        "equal" | "equals" => 0x2E,
        "capslock" | "caps" => 0x39,
        "printscreen" | "prtsc" | "print" | "sysrq" => 0x46,
        "scrolllock" => 0x47,
        "pause" | "break" => 0x48,
        "insert" | "ins" => 0x49,
        "home" => 0x4A,
        "pageup" | "pgup" => 0x4B,
        "end" => 0x4D,
        "pagedown" | "pgdn" => 0x4E,
        "right" => 0x4F,
        "left" => 0x50,
        "down" => 0x51,
        "up" => 0x52,
        "numlock" => 0x53,
        "menu" | "app" | "apps" | "contextmenu" => 0x65,
        _ => 0,
    };
    if named != 0 {
        return k(named);
    }
    // Consumer (media) and System Control (power) keys.
    let other = match lower.as_str() {
        "volumeup" | "volup" | "audiovolumeup" => HidKey::Consumer(consumer::VOLUME_UP),
        "volumedown" | "voldown" | "audiovolumedown" => HidKey::Consumer(consumer::VOLUME_DOWN),
        "mute" | "volumemute" | "audiovolumemute" => HidKey::Consumer(consumer::MUTE),
        "playpause" | "play" | "mediaplaypause" => HidKey::Consumer(consumer::PLAY_PAUSE),
        "nexttrack" | "next" | "mediatracknext" => HidKey::Consumer(consumer::NEXT_TRACK),
        "prevtrack" | "previoustrack" | "prev" | "mediatrackprevious" => HidKey::Consumer(consumer::PREV_TRACK),
        "stop" | "mediastop" => HidKey::Consumer(consumer::STOP),
        "power" | "systempower" | "powerdown" => HidKey::System(system::POWER_DOWN),
        "sleep" | "systemsleep" => HidKey::System(system::SLEEP),
        "wake" | "wakeup" | "systemwake" => HidKey::System(system::WAKE_UP),
        _ => HidKey::Keyboard(0),
    };
    if other != HidKey::Keyboard(0) {
        return Some(other);
    }
    // W3C code names via the keycode table (case-sensitive there).
    n.parse::<keycode::KeyMappingCode>()
        .ok()
        .and_then(|code| KeyMap::from_key_mapping(KeyMapping::Code(Some(code))).ok())
        .and_then(|km| keymap_to_hid(&km))
}

/// A modifier as written in a hotkey string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModifierName {
    /// Either side satisfies it (mask has the L and R bits).
    Either(u8),
    /// Exactly this side (mask has one bit).
    Exact(u8),
}

pub(crate) fn parse_modifier(lower: &str) -> Option<ModifierName> {
    use hidcast_proto::hid::modifier as m;
    use ModifierName::*;
    Some(match lower {
        "ctrl" | "control" | "ctl" => Either(m::LEFT_CTRL | m::RIGHT_CTRL),
        "lctrl" | "leftctrl" | "lcontrol" | "leftcontrol" | "controlleft" => Exact(m::LEFT_CTRL),
        "rctrl" | "rightctrl" | "rcontrol" | "rightcontrol" | "controlright" => Exact(m::RIGHT_CTRL),
        "shift" => Either(m::LEFT_SHIFT | m::RIGHT_SHIFT),
        "lshift" | "leftshift" | "shiftleft" => Exact(m::LEFT_SHIFT),
        "rshift" | "rightshift" | "shiftright" => Exact(m::RIGHT_SHIFT),
        "alt" | "option" | "opt" => Either(m::LEFT_ALT | m::RIGHT_ALT),
        "lalt" | "leftalt" | "loption" | "altleft" => Exact(m::LEFT_ALT),
        "ralt" | "rightalt" | "roption" | "altgr" | "altright" => Exact(m::RIGHT_ALT),
        "win" | "super" | "cmd" | "command" | "meta" | "gui" => Either(m::LEFT_GUI | m::RIGHT_GUI),
        "lwin" | "lsuper" | "lcmd" | "lcommand" | "lmeta" | "lgui" | "metaleft" => Exact(m::LEFT_GUI),
        "rwin" | "rsuper" | "rcmd" | "rcommand" | "rmeta" | "rgui" | "metaright" => Exact(m::RIGHT_GUI),
        _ => return None,
    })
}

/// Parse a chord such as `"Ctrl+Alt+Del"` into the keys to press, in order.
/// Side-agnostic modifiers become the left-hand key.
pub fn parse_chord(s: &str) -> Option<Vec<HidKey>> {
    let keys: Option<Vec<_>> = s.split('+').map(parse_key_name).collect();
    keys.filter(|k| !k.is_empty())
}

#[cfg(test)]
mod tests {

    #[test]
    fn caps_lock_chords_are_held_longer() {
        assert_eq!(chord_hold_ms(&[HidKey::Keyboard(CAPS_LOCK)], 30), CAPS_LOCK_MIN_HOLD_MS);
        assert_eq!(chord_hold_ms(&[HidKey::Keyboard(0xE1), HidKey::Keyboard(CAPS_LOCK)], 400), 400);
        assert_eq!(chord_hold_ms(&[HidKey::Keyboard(0x04)], 30), 30);
        assert_eq!(chord_hold_ms(&[], 30), 30);
    }

    use super::*;
    use HidKey::*;

    fn kb(u: u8) -> Option<HidKey> {
        Some(Keyboard(u))
    }

    #[test]
    fn windows_scancodes() {
        let w = |c| OsKey::Win(c).to_hid();
        assert_eq!(w(0x1E), kb(0x04)); // A
        assert_eq!(w(0x2C), kb(0x1D)); // Z
        assert_eq!(w(0x02), kb(0x1E)); // 1
        assert_eq!(w(0x1D), kb(usage::LEFT_CTRL));
        assert_eq!(w(0xE01D), kb(usage::RIGHT_CTRL));
        assert_eq!(w(0x2A), kb(usage::LEFT_SHIFT));
        assert_eq!(w(0x36), kb(usage::RIGHT_SHIFT));
        assert_eq!(w(0x38), kb(usage::LEFT_ALT));
        assert_eq!(w(0xE038), kb(usage::RIGHT_ALT));
        assert_eq!(w(0xE05B), kb(usage::LEFT_GUI));
        assert_eq!(w(0xE05C), kb(usage::RIGHT_GUI));
        assert_eq!(w(0xE048), kb(0x52)); // Up
        assert_eq!(w(0xE050), kb(0x51)); // Down
        assert_eq!(w(0xE04B), kb(0x50)); // Left
        assert_eq!(w(0xE04D), kb(0x4F)); // Right
        assert_eq!(w(0xE053), kb(usage::DELETE));
        assert_eq!(w(0x53), kb(0x63)); // Keypad .
        assert_eq!(w(0x4F), kb(0x59)); // Keypad 1
        assert_eq!(w(0xE01C), kb(0x58)); // Keypad Enter
        assert_eq!(w(0xE045), kb(0x53)); // NumLock
        assert_eq!(w(0x45), kb(0x48)); // Pause
        assert_eq!(w(0x58), kb(usage::F12));
        assert_eq!(w(0x64), kb(0x68)); // F13
        assert_eq!(w(0x76), kb(0x73)); // F24
        assert_eq!(w(0xE030), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(w(0xE02E), Some(Consumer(consumer::VOLUME_DOWN)));
        assert_eq!(w(0xE020), Some(Consumer(consumer::MUTE)));
        assert_eq!(w(0xE022), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(w(0xE019), Some(Consumer(consumer::NEXT_TRACK)));
        assert_eq!(w(0xE05F), Some(System(system::SLEEP)));
        assert_eq!(w(WIN_ALTGR_FAKE_LCTRL), None);
        assert_eq!(w(0), None);
        assert!(OsKey::Win(0x21D).is_altgr_fake_ctrl());
    }

    #[test]
    fn windows_hook_codes() {
        let w = |scan, extended| OsKey::Win(win_ll_code(scan, extended)).to_hid();
        // The hook flags Right Shift as extended; it is still Right Shift.
        assert_eq!(w(0x36, true), kb(usage::RIGHT_SHIFT));
        assert_eq!(w(0x36, false), kb(usage::RIGHT_SHIFT));
        assert_eq!(w(0x2A, false), kb(usage::LEFT_SHIFT));
        // Every other key keeps its flag.
        assert_eq!(w(0x1D, false), kb(usage::LEFT_CTRL));
        assert_eq!(w(0x1D, true), kb(usage::RIGHT_CTRL));
        assert_eq!(w(0x38, true), kb(usage::RIGHT_ALT));
        assert_eq!(w(0x53, true), kb(usage::DELETE));
        assert_eq!(w(0x53, false), kb(0x63)); // Keypad .
        assert_eq!(w(0x45, true), kb(0x53)); // NumLock
    }

    #[test]
    fn mac_keycodes() {
        let m = |c| OsKey::Mac(c).to_hid();
        assert_eq!(m(0x00), kb(0x04)); // A
        assert_eq!(m(0x06), kb(0x1D)); // Z
        assert_eq!(m(0x12), kb(0x1E)); // 1
        assert_eq!(m(0x3B), kb(usage::LEFT_CTRL));
        assert_eq!(m(0x3E), kb(usage::RIGHT_CTRL));
        assert_eq!(m(0x38), kb(usage::LEFT_SHIFT));
        assert_eq!(m(0x3C), kb(usage::RIGHT_SHIFT));
        assert_eq!(m(0x3A), kb(usage::LEFT_ALT));
        assert_eq!(m(0x3D), kb(usage::RIGHT_ALT));
        assert_eq!(m(0x37), kb(usage::LEFT_GUI));
        assert_eq!(m(0x36), kb(usage::RIGHT_GUI));
        assert_eq!(m(0x7E), kb(0x52)); // Up
        assert_eq!(m(0x7D), kb(0x51)); // Down
        assert_eq!(m(0x7B), kb(0x50)); // Left
        assert_eq!(m(0x7C), kb(0x4F)); // Right
        assert_eq!(m(0x75), kb(usage::DELETE)); // forward delete
        assert_eq!(m(0x33), kb(0x2A)); // Backspace ("delete")
        assert_eq!(m(0x53), kb(0x59)); // Keypad 1
        assert_eq!(m(0x4C), kb(0x58)); // Keypad Enter
        assert_eq!(m(0x6F), kb(usage::F12));
        assert_eq!(m(0x69), kb(0x68)); // F13
        assert_eq!(m(0x5A), kb(0x6F)); // F20
        assert_eq!(m(0x48), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(m(0x4A), Some(Consumer(consumer::MUTE)));
        assert_eq!(m(0xFFFF), None);
    }

    #[test]
    fn mac_media_keys() {
        assert_eq!(mac_nx_keytype_to_hid(16), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(mac_nx_keytype_to_hid(0), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(mac_nx_keytype_to_hid(7), Some(Consumer(consumer::MUTE)));
        assert_eq!(mac_nx_keytype_to_hid(17), Some(Consumer(consumer::NEXT_TRACK)));
        assert_eq!(mac_nx_keytype_to_hid(4), None); // caps lock handled elsewhere
    }

    #[test]
    fn evdev_codes() {
        let e = |c| OsKey::Evdev(c).to_hid();
        assert_eq!(e(30), kb(0x04)); // KEY_A
        assert_eq!(e(44), kb(0x1D)); // KEY_Z
        assert_eq!(e(2), kb(0x1E)); // KEY_1
        assert_eq!(e(29), kb(usage::LEFT_CTRL));
        assert_eq!(e(97), kb(usage::RIGHT_CTRL));
        assert_eq!(e(42), kb(usage::LEFT_SHIFT));
        assert_eq!(e(54), kb(usage::RIGHT_SHIFT));
        assert_eq!(e(56), kb(usage::LEFT_ALT));
        assert_eq!(e(100), kb(usage::RIGHT_ALT));
        assert_eq!(e(125), kb(usage::LEFT_GUI));
        assert_eq!(e(126), kb(usage::RIGHT_GUI));
        assert_eq!(e(103), kb(0x52)); // Up
        assert_eq!(e(108), kb(0x51)); // Down
        assert_eq!(e(105), kb(0x50)); // Left
        assert_eq!(e(106), kb(0x4F)); // Right
        assert_eq!(e(111), kb(usage::DELETE));
        assert_eq!(e(79), kb(0x59)); // KP1
        assert_eq!(e(96), kb(0x58)); // KPEnter
        assert_eq!(e(88), kb(usage::F12));
        assert_eq!(e(183), kb(0x68)); // F13
        assert_eq!(e(194), kb(0x73)); // F24
        assert_eq!(e(115), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(e(114), Some(Consumer(consumer::VOLUME_DOWN)));
        assert_eq!(e(113), Some(Consumer(consumer::MUTE)));
        assert_eq!(e(164), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(e(163), Some(Consumer(consumer::NEXT_TRACK)));
        assert_eq!(e(116), Some(System(system::POWER_DOWN)));
        assert_eq!(e(142), Some(System(system::SLEEP)));
        assert_eq!(e(0), None);
    }

    #[test]
    fn win_media_vk_fallback() {
        assert_eq!(win_media_vk_to_hid(0xAF), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(win_media_vk_to_hid(0xB3), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(win_media_vk_to_hid(0x41), None);
    }

    #[test]
    fn key_names() {
        assert_eq!(parse_key_name("F12"), kb(usage::F12));
        assert_eq!(parse_key_name("f24"), kb(0x73));
        assert_eq!(parse_key_name("a"), kb(0x04));
        assert_eq!(parse_key_name("L"), kb(0x0F));
        assert_eq!(parse_key_name("0"), kb(0x27));
        assert_eq!(parse_key_name("Del"), kb(usage::DELETE));
        assert_eq!(parse_key_name("RCtrl"), kb(usage::RIGHT_CTRL));
        assert_eq!(parse_key_name("Ctrl"), kb(usage::LEFT_CTRL));
        assert_eq!(parse_key_name("AltGr"), kb(usage::RIGHT_ALT));
        assert_eq!(parse_key_name("KP5"), kb(0x5D));
        assert_eq!(parse_key_name("0x45"), kb(0x45));
        assert_eq!(parse_key_name("KeyQ"), kb(0x14));
        assert_eq!(parse_key_name("MediaPlayPause"), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(parse_key_name("NoSuchKey"), None);
        assert_eq!(
            parse_chord("Ctrl+Alt+Del"),
            Some(vec![Keyboard(usage::LEFT_CTRL), Keyboard(usage::LEFT_ALT), Keyboard(usage::DELETE)])
        );
        assert_eq!(parse_chord("Ctrl+Bogus"), None);
    }

    #[test]
    fn media_and_power_names() {
        assert_eq!(parse_key_name("VolumeUp"), Some(Consumer(consumer::VOLUME_UP)));
        assert_eq!(parse_key_name("voldown"), Some(Consumer(consumer::VOLUME_DOWN)));
        assert_eq!(parse_key_name("Mute"), Some(Consumer(consumer::MUTE)));
        assert_eq!(parse_key_name("PlayPause"), Some(Consumer(consumer::PLAY_PAUSE)));
        assert_eq!(parse_key_name("Power"), Some(System(system::POWER_DOWN)));
        assert_eq!(parse_key_name("Sleep"), Some(System(system::SLEEP)));
        assert_eq!(parse_key_name("Wake"), Some(System(system::WAKE_UP)));
    }
}
