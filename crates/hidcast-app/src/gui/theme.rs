//! Colour tokens and type scale (ISA-101 "high-performance HMI": grey and calm
//! when normal, colour only for states that need attention), mapped onto the
//! gpui-component theme so stock components match.
//!
//! - The line between the two computers has the colour of the receiver's
//!   light: green when linked, blue while in control, amber for a receiver
//!   plugged in here, red for one with no key or another computer's.
//! - Blue is the captured / command layer colour: the frame round the
//!   window, the receiver's node, the pill at the top of the screen.
//! - Red otherwise only for an auto-release or an error.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

/// Neutral surface tokens for one appearance.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub surface: Hsla,
    pub raised: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub hairline: Hsla,
    /// Keycap edge (a step darker than the hairline).
    pub cap_edge: Hsla,
    /// Hover wash on surface.
    pub hover: Hsla,
}

pub fn hex(v: u32) -> Hsla {
    rgb(v).into()
}

// The state colours, the same as the receiver's light (firmware `led.rs`):
// green = linked, blue = controlling, amber = plugged in here and waiting,
// red = no key, or not this computer's.
pub const GREEN: u32 = 0x2E9E6A;
pub const BLUE: u32 = 0x2F6FED;
pub const ON_BLUE: u32 = 0xFFFFFF;
pub const AMBER: u32 = 0xF0A202;
pub const RED: u32 = 0xD64541;

pub fn green() -> Hsla {
    hex(GREEN)
}
/// In control of the other computer: the frame, the line, the receiver's
/// node, the pill at the top of the screen.
pub fn control() -> Hsla {
    hex(BLUE)
}
/// Text and marks on [`control`].
pub fn on_control() -> Hsla {
    hex(ON_BLUE)
}
pub fn amber() -> Hsla {
    hex(AMBER)
}
pub fn red() -> Hsla {
    hex(RED)
}

impl Palette {
    pub fn light() -> Self {
        Palette {
            dark: false,
            surface: hex(0xF5F6F8),
            raised: hex(0xFFFFFF),
            text: hex(0x15181C),
            muted: hex(0x5E6670),
            hairline: hex(0xE1E4E8),
            cap_edge: hex(0xC9CED5),
            hover: hex(0xEBEDF0),
        }
    }
    pub fn dark() -> Self {
        Palette {
            dark: true,
            surface: hex(0x1D2026),
            raised: hex(0x272B32),
            text: hex(0xE7E9EC),
            muted: hex(0x9AA2AC),
            hairline: hex(0x343941),
            cap_edge: hex(0x464C56),
            hover: hex(0x2C3037),
        }
    }
    pub fn get(cx: &App) -> Self {
        if Theme::global(cx).is_dark() { Self::dark() } else { Self::light() }
    }
}

/// Type scale: 22 / 15 / 13 / 12, weights 600 / 400.
pub mod size {
    pub const TITLE: f32 = 22.0;
    pub const HEADING: f32 = 15.0;
    pub const BODY: f32 = 13.0;
    pub const SMALL: f32 = 12.0;
}

/// Tabular figures (signal, counts, versions).
pub fn tabular() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// Load the light or dark theme and override it with our tokens.
pub fn apply(dark: bool, cx: &mut App) {
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let p = if dark { Palette::dark() } else { Palette::light() };
    Theme::update(cx, |t| {
        t.font_size = px(size::BODY);
        t.radius = px(6.);
        t.radius_lg = px(10.);
        t.shadow = false;
        let c = &mut t.colors;
        c.background = p.surface;
        c.foreground = p.text;
        c.border = p.hairline;
        c.input = p.cap_edge;
        c.muted = p.hover;
        c.muted_foreground = p.muted;
        c.popover = p.raised;
        c.popover_foreground = p.text;
        c.accent = p.hover;
        c.accent_foreground = p.text;
        c.list_hover = p.hover;
        c.list_active = p.hover;
        // Focus ring: calm but unmistakable.
        c.ring = p.muted;
        // Primary = ink: the one strong neutral button.
        c.primary = if dark { hex(0xD9DCE0) } else { p.text };
        c.primary_foreground = p.raised;
        c.primary_hover = if dark { hex(0xE9EBEE) } else { hex(0x2A2F36) };
        c.primary_active = if dark { hex(0xC9CDD3) } else { hex(0x000000) };
        c.button_primary = c.primary;
        c.button_primary_foreground = c.primary_foreground;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.secondary = p.raised;
        c.secondary_foreground = p.text;
        c.secondary_hover = p.hover;
        c.secondary_active = p.hairline;
        c.button = p.raised;
        c.button_foreground = p.text;
        c.button_hover = p.hover;
        c.button_active = p.hairline;
        c.danger = red();
        c.warning = amber();
        c.success = green();
        c.switch = p.cap_edge;
        c.progress_bar = p.text;
        c.overlay = hsla(0., 0., 0., if dark { 0.45 } else { 0.25 });
        c.window_border = p.hairline;
    });
}
