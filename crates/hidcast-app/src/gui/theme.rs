//! Colour tokens and type scale (ISA-101 "high-performance HMI": grey and calm
//! when normal, colour only for states that need attention), mapped onto the
//! gpui-component theme so stock components match.
//!
//! - The line between the two computers has the colour of the receiver's
//!   light: green when linked, blue while in control, amber for a receiver
//!   plugged in here, red for one with no key or another computer's.
//! - Blue is the captured / command layer colour: the hero panel, lit, with
//!   an edge that breathes as the receiver's light does; the receiver's
//!   node; the pill at the top of the screen.
//! - Red otherwise only for an auto-release or an error.
//!
//! The window is laid out as a control console: a deep ground, raised
//! panels on it, and wells sunk into the panels. A panel carries its state
//! as a [`Signal`]: its tint, its edge and its glow ([`PanelLook`]).

use gpui_kit::component::scroll::ScrollbarMode;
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
    /// The control blue for lights, lines and tints: lighter on a dark
    /// ground, so it reads without glaring on either.
    pub accent: Hsla,
}

impl Palette {
    /// The pill at the edge of what scrolls: a grey that shows on the
    /// ground and on a sheet alike, and is no louder than a keycap's edge.
    pub fn scroll_pill(&self) -> Hsla {
        mix(self.cap_edge, self.muted, SCROLL_PILL)
    }
}

/// How far the scroll pill is from a keycap's edge towards the muted text.
const SCROLL_PILL: f32 = 0.4;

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
/// In control of the other computer: the line, the receiver's node, the
/// pill at the top of the screen. (Lights and tints: [`Palette::accent`].)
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
            surface: hex(0xEEF0F3),
            raised: hex(0xFFFFFF),
            text: hex(0x15181C),
            muted: hex(0x5E6670),
            hairline: hex(0xDDE1E6),
            cap_edge: hex(0xC3C9D1),
            hover: hex(0xE6E9ED),
            accent: hex(BLUE),
        }
    }
    pub fn dark() -> Self {
        Palette {
            dark: true,
            surface: hex(0x15171C),
            raised: hex(0x20242B),
            text: hex(0xE7E9EC),
            muted: hex(0x9AA2AC),
            hairline: hex(0x30353D),
            cap_edge: hex(0x454B55),
            hover: hex(0x2A2F37),
            accent: hex(0x6B9CFA),
        }
    }
    pub fn get(cx: &App) -> Self {
        if Theme::global(cx).is_dark() { Self::dark() } else { Self::light() }
    }
}

/// `a` with `t` of `b` mixed in, opaque: a tint that can sit under text and
/// cover what is behind it.
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    let m = |x: f32, y: f32| x + (y - x) * t;
    Rgba { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: 1. }.into()
}

/// What a panel says about its state, from across a desk.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Signal {
    /// Normal: grey and calm.
    #[default]
    Calm,
    /// In control of the other computer: the control blue, lit.
    Live,
    /// A receiver plugged in here, waiting: amber.
    Standby,
    /// No key, an error, control came back on its own: red.
    Fault,
}

/// A panel's surface for one [`Signal`].
#[derive(Clone, Copy)]
pub struct PanelLook {
    /// The panel's own colour.
    pub fill: Hsla,
    /// Its edge, from the top left corner to the bottom right one.
    pub edge: (Hsla, Hsla),
    /// The strip along its bottom (the legend under the button).
    pub deck: Hsla,
    /// The line between the panel and that strip.
    pub seam: Hsla,
    /// A well sunk into the panel (the two ends of the route): the panel's
    /// own colour, a step darker.
    pub well: Hsla,
    /// The light it throws on the ground round it.
    pub glow: Option<Hsla>,
    /// The fine dot texture of a live surface.
    pub dots: Option<Hsla>,
}

impl Palette {
    /// The state colour of a signal (none while calm).
    pub fn signal(&self, s: Signal) -> Option<Hsla> {
        match s {
            Signal::Calm => None,
            Signal::Live => Some(self.accent),
            Signal::Standby => Some(amber()),
            Signal::Fault => Some(red()),
        }
    }

    pub fn panel(&self, s: Signal) -> PanelLook {
        // A touch off the hairline colour: the screenshot harness tells the
        // panel's edge from the tool group's dividers by it.
        let calm_edge = mix(self.hairline, self.cap_edge, 0.35);
        let well = |fill: Hsla| if self.dark { mix(fill, hex(0x000000), 0.3) } else { mix(fill, hex(0x1B2B4B), 0.075) };
        let Some(c) = self.signal(s) else {
            return PanelLook {
                well: well(self.raised),
                fill: self.raised,
                edge: (calm_edge, calm_edge),
                deck: mix(self.raised, self.surface, if self.dark { 0.55 } else { 0.5 }),
                seam: mix(self.raised, self.hairline, 0.8),
                glow: None,
                dots: None,
            };
        };
        let live = s == Signal::Live;
        // Live is the one state that is lit; the others are tinted.
        let (fill, deck, edge, glow) = match (live, self.dark) {
            (true, true) => (0.17, 0.26, (0.95, 0.4), 0.32),
            (true, false) => (0.09, 0.15, (0.9, 0.4), 0.22),
            (false, true) => (0.07, 0.11, (0.5, 0.3), 0.),
            (false, false) => (0.05, 0.08, (0.55, 0.32), 0.),
        };
        PanelLook {
            well: well(mix(self.raised, c, fill)),
            fill: mix(self.raised, c, fill),
            edge: (mix(self.raised, c, edge.0), mix(self.raised, c, edge.1)),
            deck: mix(self.raised, c, deck),
            seam: mix(self.raised, c, if live { 0.4 } else { 0.22 }),
            glow: live.then(|| c.opacity(glow)),
            dots: live.then(|| c.opacity(if self.dark { 0.3 } else { 0.26 })),
        }
    }
}

/// The receiver's slow breath (firmware `led.rs`): down and up once in four
/// seconds, squared so it looks even to the eye. `t` is seconds since the
/// breath began; it begins full. 1 = full, 0 = the bottom of the breath.
pub fn breath(t: f32) -> f32 {
    const PERIOD: f32 = 4.;
    let x = (t.max(0.) % PERIOD) / PERIOD;
    let up = if x < 0.5 { 1. - 2. * x } else { 2. * x - 1. };
    up * up
}

/// Corner radii: controls 7, wells and groups 10 / 12, the hero panel 16.
pub mod radius {
    pub const CONTROL: f32 = 7.;
    pub const WELL: f32 = 10.;
    pub const GROUP: f32 = 12.;
    pub const PANEL: f32 = 16.;
}

/// Type scale: 20 / 15 / 13 / 12, weights 600 / 400.
pub mod size {
    pub const TITLE: f32 = 20.0;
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
        t.radius = px(radius::CONTROL);
        t.radius_lg = px(radius::GROUP + 2.);
        // Depth where there is some: buttons are keys on the console, and
        // dialogs and menus float over it.
        t.shadow = true;
        // What scrolls says so: its pill is there whenever there is more
        // than fits, not only under the pointer or while scrolling (the
        // system's habit, which leaves nothing to see in a still window).
        t.scrollbar_mode = ScrollbarMode::Always;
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
        // The scroll pill, in the gutter beside the content: no track.
        c.scrollbar = transparent_black();
        c.scrollbar_thumb = p.scroll_pill();
        c.scrollbar_thumb_hover = p.muted;
    });
}

#[cfg(test)]
mod tests {
    use super::breath;

    /// The breath begins full, is at its bottom after two seconds and full
    /// again after four, as the receiver's slow breath.
    #[test]
    fn breath_begins_full_and_takes_four_seconds() {
        assert_eq!(breath(0.), 1.);
        assert!(breath(2.) < 1e-6);
        assert!((breath(4.) - 1.).abs() < 1e-5);
        assert!((breath(1.) - 0.25).abs() < 1e-6, "squared: a quarter at half way down");
        assert!((breath(5.) - breath(1.)).abs() < 1e-5);
        assert_eq!(breath(-1.), 1.);
    }
}
