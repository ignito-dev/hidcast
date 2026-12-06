//! The QR code of a phone-pairing invite: its grid, for the window to draw
//! and the terminal to print.

use qrcode::{Color, EcLevel, QrCode};

/// Light modules around the code, which a scanner needs to find it.
pub const QUIET: usize = 4;

/// One QR code. It is as secret as the text it holds, so it has no `Debug`
/// that prints the grid.
#[derive(Clone, PartialEq, Eq)]
pub struct Qr {
    width: usize,
    dark: Vec<bool>,
}

impl std::fmt::Debug for Qr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Qr({0}×{0})", self.width)
    }
}

impl Qr {
    pub fn new(text: &str) -> Result<Self, String> {
        let code = QrCode::with_error_correction_level(text, EcLevel::M).map_err(|e| e.to_string())?;
        Ok(Self { width: code.width(), dark: code.to_colors().into_iter().map(|c| c == Color::Dark).collect() })
    }

    /// Modules along one side, without the quiet zone.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Outside the code is light.
    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }

    /// The dark modules as horizontal runs `(x, y, length)`: far fewer
    /// rectangles to paint than one a module.
    pub fn runs(&self) -> Vec<(usize, usize, usize)> {
        let mut v = Vec::new();
        for y in 0..self.width {
            let mut x = 0;
            while x < self.width {
                if self.dark(x, y) {
                    let from = x;
                    while self.dark(x, y) {
                        x += 1;
                    }
                    v.push((from, y, x - from));
                } else {
                    x += 1;
                }
            }
        }
        v
    }

    /// For a terminal: two rows of modules a line with half blocks, black
    /// on white with the quiet zone, whatever the terminal's own colours.
    pub fn terminal(&self) -> String {
        const BLACK_ON_WHITE: &str = "\x1b[38;5;16;48;5;231m";
        const RESET: &str = "\x1b[0m";
        let side = self.width + 2 * QUIET;
        // Coordinates with the quiet zone; outside the code is light.
        let dark = |x: usize, y: usize| x >= QUIET && y >= QUIET && self.dark(x - QUIET, y - QUIET);
        let mut s = String::new();
        for y in (0..side).step_by(2) {
            s.push_str(BLACK_ON_WHITE);
            for x in 0..side {
                s.push(match (dark(x, y), dark(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
            s.push_str(RESET);
            s.push('\n');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The longest invite there is (a 32-byte name): 133 characters.
    fn longest() -> String {
        let text = hidcast_core::pairing::create_invite(u64::MAX, &[0xA5; 32], &"W".repeat(40));
        assert_eq!(text.len(), 133);
        text
    }

    #[test]
    fn an_invite_fits_a_small_code() {
        // Uppercase text goes in alphanumeric mode: version 6 (41 modules)
        // at the most. As bytes it would need version 7.
        let q = Qr::new(&longest()).unwrap();
        assert!(q.width() <= 41, "{}", q.width());
        // The three finder patterns: a dark 7×7 ring in each corner but the
        // bottom right.
        let w = q.width();
        for (cx, cy) in [(0, 0), (w - 7, 0), (0, w - 7)] {
            for i in 0..7 {
                assert!(q.dark(cx + i, cy) && q.dark(cx + i, cy + 6) && q.dark(cx, cy + i) && q.dark(cx + 6, cy + i));
            }
            assert!(!q.dark(cx + 1, cy + 1) && q.dark(cx + 3, cy + 3));
        }
        assert!(!q.dark(w, 0) && !q.dark(0, w), "outside is light");
    }

    #[test]
    fn runs_cover_exactly_the_dark_modules() {
        let q = Qr::new(&longest()).unwrap();
        let mut seen = vec![false; q.width() * q.width()];
        for (x, y, n) in q.runs() {
            for i in x..x + n {
                assert!(!seen[y * q.width() + i]);
                seen[y * q.width() + i] = true;
            }
        }
        assert_eq!(seen, q.dark);
    }

    #[test]
    fn the_terminal_code_has_its_quiet_zone() {
        let q = Qr::new("HIDCAST2:ABC").unwrap();
        let side = q.width() + 2 * QUIET;
        let text = q.terminal();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), side.div_ceil(2));
        let plain = |l: &str| l.replace("\x1b[38;5;16;48;5;231m", "").replace("\x1b[0m", "");
        for l in &lines {
            assert_eq!(plain(l).chars().count(), side, "{l:?}");
        }
        // Four light modules above the code: two blank lines.
        assert!(plain(lines[0]).trim().is_empty() && plain(lines[1]).trim().is_empty());
        // The top-left finder's first two rows: a bar over a ring's edges.
        assert!(plain(lines[2]).starts_with("    █▀▀▀▀▀█ "), "{:?}", plain(lines[2]));
        assert!(!format!("{q:?}").contains('█'));
    }
}
