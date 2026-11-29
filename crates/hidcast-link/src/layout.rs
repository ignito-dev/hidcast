//! Character → keystroke tables for typing text on the target.
//!
//! HID sends key *positions*, so the result depends on the keyboard layout
//! the target OS has configured. Characters a layout can't produce are
//! refused, never guessed.

use std::fmt;
use std::str::FromStr;

use hidcast_proto::hid::modifier;

/// One keystroke: a Keyboard-page usage plus the modifiers to hold with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub usage: u8,
    pub modifiers: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Layout {
    /// US English (ANSI).
    #[default]
    EnUs,
    /// United Kingdom, Windows/Linux (ISO): `"` on Shift+2, `£` on Shift+3,
    /// `@` on Shift+', `#~` next to Enter, `\|` left of Z, AltGr+4 = `€`.
    EnGb,
    /// British, macOS (ISO): `@` on Shift+2, `£` on Shift+3, `#` on
    /// Option+3, `€` on Option+2; otherwise like US.
    EnGbMac,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("unknown keyboard layout {0:?} (supported: {supported})", supported = Layout::ALL_NAMES.join(", "))]
    UnknownLayout(String),
    #[error("character {ch:?} (U+{code:04X}) at position {pos} cannot be typed with layout {layout}", code = *ch as u32)]
    Unsupported { ch: char, pos: usize, layout: Layout },
}

impl Layout {
    pub const ALL_NAMES: &'static [&'static str] = &["en-US", "en-GB", "en-GB-mac"];

    pub fn name(self) -> &'static str {
        match self {
            Layout::EnUs => "en-US",
            Layout::EnGb => "en-GB",
            Layout::EnGbMac => "en-GB-mac",
        }
    }

    /// The keystroke for `c`, or `None` if this layout can't type it.
    /// `'\n'` is Enter, `'\t'` Tab; `'\r'` is handled by [`Layout::strokes`].
    pub fn stroke(self, c: char) -> Option<Stroke> {
        match self {
            Layout::EnUs => en_us(c),
            Layout::EnGb => en_gb(c),
            Layout::EnGbMac => en_gb_mac(c),
        }
    }

    /// Convert a whole string up front, so nothing is typed if any character
    /// is unsupported. `"\r\n"` and a lone `'\r'` both become one Enter.
    pub fn strokes(self, text: &str) -> Result<Vec<Stroke>, LayoutError> {
        let mut out = Vec::with_capacity(text.len());
        let mut chars = text.chars().enumerate().peekable();
        while let Some((pos, c)) = chars.next() {
            let c = if c == '\r' {
                if matches!(chars.peek(), Some((_, '\n'))) {
                    continue;
                }
                '\n'
            } else {
                c
            };
            out.push(self.stroke(c).ok_or(LayoutError::Unsupported { ch: c, pos, layout: self })?);
        }
        Ok(out)
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Layout {
    type Err = LayoutError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "en-us" | "us" | "en" => Ok(Layout::EnUs),
            "en-gb" | "uk" | "gb" | "en-gb-win" => Ok(Layout::EnGb),
            "en-gb-mac" | "uk-mac" | "gb-mac" => Ok(Layout::EnGbMac),
            _ => Err(LayoutError::UnknownLayout(s.to_string())),
        }
    }
}

fn en_us(c: char) -> Option<Stroke> {
    const S: u8 = modifier::LEFT_SHIFT;
    let plain = |usage| Some(Stroke { usage, modifiers: 0 });
    let shift = |usage| Some(Stroke { usage, modifiers: S });
    match c {
        'a'..='z' => plain(0x04 + (c as u8 - b'a')),
        'A'..='Z' => shift(0x04 + (c as u8 - b'A')),
        '1'..='9' => plain(0x1E + (c as u8 - b'1')),
        '0' => plain(0x27),
        '!' => shift(0x1E),
        '@' => shift(0x1F),
        '#' => shift(0x20),
        '$' => shift(0x21),
        '%' => shift(0x22),
        '^' => shift(0x23),
        '&' => shift(0x24),
        '*' => shift(0x25),
        '(' => shift(0x26),
        ')' => shift(0x27),
        '\n' => plain(0x28),
        '\t' => plain(0x2B),
        ' ' => plain(0x2C),
        '-' => plain(0x2D),
        '_' => shift(0x2D),
        '=' => plain(0x2E),
        '+' => shift(0x2E),
        '[' => plain(0x2F),
        '{' => shift(0x2F),
        ']' => plain(0x30),
        '}' => shift(0x30),
        '\\' => plain(0x31),
        '|' => shift(0x31),
        ';' => plain(0x33),
        ':' => shift(0x33),
        '\'' => plain(0x34),
        '"' => shift(0x34),
        '`' => plain(0x35),
        '~' => shift(0x35),
        ',' => plain(0x36),
        '<' => shift(0x36),
        '.' => plain(0x37),
        '>' => shift(0x37),
        '/' => plain(0x38),
        '?' => shift(0x38),
        _ => None,
    }
}

/// UK (Windows/Linux, ISO). Differences from US only.
fn en_gb(c: char) -> Option<Stroke> {
    const S: u8 = modifier::LEFT_SHIFT;
    const ALTGR: u8 = modifier::RIGHT_ALT;
    let k = |usage, modifiers| Some(Stroke { usage, modifiers });
    match c {
        '"' => k(0x1F, S),
        '£' => k(0x20, S),
        '\'' => k(0x34, 0),
        '@' => k(0x34, S),
        '#' => k(0x32, 0), // Non-US # (ISO key next to Enter)
        '~' => k(0x32, S),
        '\\' => k(0x64, 0), // Non-US \ (ISO key left of Z)
        '|' => k(0x64, S),
        '`' => k(0x35, 0),
        '¬' => k(0x35, S),
        '¦' => k(0x35, ALTGR),
        '€' => k(0x21, ALTGR),
        _ => en_us(c),
    }
}

/// British (macOS, ISO). Differences from US only. `@`, `"` and `~` verified
/// on a real British-layout Mac.
fn en_gb_mac(c: char) -> Option<Stroke> {
    const S: u8 = modifier::LEFT_SHIFT;
    const OPT: u8 = modifier::LEFT_ALT;
    let k = |usage, modifiers| Some(Stroke { usage, modifiers });
    match c {
        '£' => k(0x20, S),
        '#' => k(0x20, OPT),
        '€' => k(0x1F, OPT),
        _ => en_us(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_ascii_all_covered() {
        for c in (0x20u8..0x7F).map(char::from) {
            assert!(Layout::EnUs.stroke(c).is_some(), "{c:?}");
        }
    }

    #[test]
    fn uk_layouts_cover_ascii_and_differ_where_expected() {
        for l in [Layout::EnGb, Layout::EnGbMac] {
            for c in (0x20u8..0x7F).map(char::from) {
                assert!(l.stroke(c).is_some(), "{l} {c:?}");
            }
            assert!(l.stroke('£').is_some() && l.stroke('€').is_some(), "{l}");
        }
        let gb = |c| Layout::EnGb.stroke(c).unwrap();
        assert_eq!(gb('@'), Stroke { usage: 0x34, modifiers: modifier::LEFT_SHIFT });
        assert_eq!(gb('"'), Stroke { usage: 0x1F, modifiers: modifier::LEFT_SHIFT });
        assert_eq!(gb('#'), Stroke { usage: 0x32, modifiers: 0 });
        assert_eq!(gb('\\'), Stroke { usage: 0x64, modifiers: 0 });
        let mac = |c| Layout::EnGbMac.stroke(c).unwrap();
        assert_eq!(mac('#'), Stroke { usage: 0x20, modifiers: modifier::LEFT_ALT });
        assert_eq!(mac('@'), Layout::EnUs.stroke('@').unwrap());
        assert_eq!("uk".parse::<Layout>().unwrap(), Layout::EnGb);
        assert_eq!("en-GB-mac".parse::<Layout>().unwrap(), Layout::EnGbMac);
    }

    #[test]
    fn samples() {
        let s = |c| Layout::EnUs.stroke(c).unwrap();
        assert_eq!(s('a'), Stroke { usage: 0x04, modifiers: 0 });
        assert_eq!(s('Z'), Stroke { usage: 0x1D, modifiers: modifier::LEFT_SHIFT });
        assert_eq!(s('0'), Stroke { usage: 0x27, modifiers: 0 });
        assert_eq!(s('?'), Stroke { usage: 0x38, modifiers: modifier::LEFT_SHIFT });
        assert_eq!(s('\n').usage, 0x28);
    }

    #[test]
    fn refuses_unknown_and_handles_crlf() {
        let e = Layout::EnUs.strokes("ok é").unwrap_err();
        assert_eq!(e, LayoutError::Unsupported { ch: 'é', pos: 3, layout: Layout::EnUs });
        assert_eq!(Layout::EnUs.strokes("a\r\nb\rc").unwrap().len(), 5);
        assert_eq!("en-US".parse::<Layout>().unwrap(), Layout::EnUs);
        assert!("de-DE".parse::<Layout>().is_err());
    }
}
