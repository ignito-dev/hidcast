//! Small presentational pieces: the console's panels, groups and wells,
//! keycaps, status lights, signal bars, lamps.

use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{self, Palette, Signal, radius, size};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CapSize {
    Small,
    Large,
}

/// Where a keycap sits (its colours follow the background).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CapOn {
    Surface,
    Control,
}

/// The lower edge of a key: a step darker than its other edges.
pub fn cap_foot(p: &Palette) -> Hsla {
    theme::mix(p.cap_edge, if p.dark { hsla(0., 0., 0., 1.) } else { p.text }, if p.dark { 0.45 } else { 0.16 })
}

/// The face of a key: lit from above.
pub fn cap_face(p: &Palette) -> Background {
    let (top, bottom) = if p.dark {
        (theme::mix(p.raised, hsla(0., 0., 1., 1.), 0.11), theme::mix(p.raised, hsla(0., 0., 1., 1.), 0.05))
    } else {
        (p.raised, theme::mix(p.raised, p.surface, 0.75))
    };
    linear_gradient(180., linear_color_stop(top, 0.), linear_color_stop(bottom, 1.))
}

/// One keycap: `[Right ⌥]`.
pub fn keycap(label: impl Into<SharedString>, sz: CapSize, on: CapOn, p: &Palette) -> Div {
    let (bg, fg, edge, foot) = match on {
        CapOn::Surface => (cap_face(p), p.text, p.cap_edge, cap_foot(p)),
        CapOn::Control => {
            let white = theme::on_control();
            (
                linear_gradient(180., linear_color_stop(white.opacity(0.3), 0.), linear_color_stop(white.opacity(0.16), 1.)),
                white,
                white.opacity(0.5),
                hsla(0., 0., 0., 0.28),
            )
        }
    };
    let (h, text, padx, radius) = match sz {
        // A key has room round its legend: 8 px beside it, and a face
        // 22 px high over the 2 px foot.
        CapSize::Small => (px(24.), px(size::SMALL), px(8.), px(6.)),
        CapSize::Large => (px(32.), px(size::HEADING), px(10.), px(7.)),
    };
    // The key's foot is a second shape under its face, as on the phone's
    // keys, so the face keeps all four of its corners.
    div().flex().flex_none().h(h).pb(px(2.)).rounded(radius).bg(foot).child(
        div()
            .flex()
            .items_center()
            .justify_center()
            .min_w(h)
            .px(padx)
            .rounded(radius)
            .bg(bg)
            .border_1()
            .border_color(edge)
            .text_color(fg)
            .text_size(text)
            .font_weight(FontWeight::MEDIUM)
            .line_height(relative(1.))
            .child(label.into()),
    )
}

/// One size for every control. The kit's own sizes are set in rems, and a
/// rem here is the body text (13 px): its small button is 19 px high with
/// 6 px beside the text, its smallest 16 px with 3 px. So every button,
/// menu and choice takes the height of a text field and the same room
/// beside its text.
pub mod ctl {
    /// As high as a text field (the kit's medium: 2 rem).
    pub const H: f32 = 26.;
    /// Beside the text of a button or a menu.
    pub const PAD: f32 = 12.;
    /// Beside the text of one choice of several.
    pub const TIGHT: f32 = 10.;
    /// Beside the text of a key of the other keyboard: the five keys of
    /// the main view stand in one line at the window's smallest size.
    pub const KEY: f32 = 7.;
    /// Beside the text of a button without an edge; rows that start with
    /// one pull it back by as much, so its text stands on the margin.
    pub const GHOST: f32 = 8.;
    /// The one action a view is about (set up, update).
    pub const MAIN_H: f32 = 32.;
    pub const MAIN_PAD: f32 = 18.;
}

/// The sizes of [`ctl`], on a button.
pub trait Control: Styled + Sized {
    /// A button or a menu.
    fn ctl(self) -> Self {
        self.h(px(ctl::H)).px(px(ctl::PAD))
    }
    /// One choice of several in a row.
    fn ctl_seg(self) -> Self {
        self.h(px(ctl::H)).px(px(ctl::TIGHT))
    }
    /// A key of the other computer's keyboard.
    fn ctl_key(self) -> Self {
        self.h(px(ctl::H)).min_w(px(ctl::H)).px(px(ctl::KEY))
    }
    /// A button without an edge.
    fn ctl_ghost(self) -> Self {
        self.h(px(ctl::H)).px(px(ctl::GHOST))
    }
    /// A button that is only a symbol: a square.
    fn ctl_icon(self) -> Self {
        self.w(px(ctl::H)).h(px(ctl::H))
    }
    /// The one action a view is about.
    fn ctl_main(self) -> Self {
        self.h(px(ctl::MAIN_H)).px(px(ctl::MAIN_PAD))
    }
}

impl Control for gpui_kit::component::button::Button {}

/// A row of keycaps with small gaps: `[Right ⌥][Right ⌥]`.
pub fn keycaps(keys: &[String], sz: CapSize, on: CapOn, p: &Palette) -> Div {
    let gap = if sz == CapSize::Large { px(6.) } else { px(4.) };
    div().flex().flex_none().items_center().gap(gap).children(keys.iter().map(|k| keycap(k.clone(), sz, on, p)))
}

/// A filled status dot.
pub fn dot(color: Hsla, d: f32) -> Div {
    div().flex_none().size(px(d)).rounded_full().bg(color)
}

/// A status light, as the receiver's own: a dot that throws light while
/// `lit`.
pub fn light(color: Hsla, lit: bool) -> Div {
    dot(color, 10.).when(lit, |d| d.shadow(vec![glow(color.opacity(0.85), 7.)]))
}

/// Light thrown evenly round a shape.
pub fn glow(color: Hsla, blur: f32) -> BoxShadow {
    BoxShadow { color, offset: point(px(0.), px(0.)), blur_radius: px(blur), spread_radius: px(0.), inset: false }
}

/// The faint shadow that lifts a panel or a group off the ground.
fn lift(p: &Palette) -> BoxShadow {
    BoxShadow {
        color: hsla(0., 0., 0., if p.dark { 0.28 } else { 0.07 }),
        offset: point(px(0.), px(1.)),
        blur_radius: px(3.),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The edge of a panel (px), the same in every state so nothing in it moves.
pub const PANEL_EDGE: f32 = 1.;
/// How far a live panel's light reaches (px). What scrolls a panel leaves
/// that much room round it, or the light is cut off.
pub const PANEL_GLOW: f32 = 10.;

/// The console's main surface: the hero of the main view, the picture of
/// the receiver view. Its tint, edge and glow say the state
/// ([`theme::PanelLook`]); live, it also has the fine dot texture of the
/// phone's trackpad. `content` fills it edge to edge: a child that reaches
/// its bottom rounds its own corners by [`panel_inner_radius`].
pub fn panel(signal: Signal, p: &Palette, content: impl IntoElement) -> Div {
    panel_lit(signal, 1., p, content)
}

/// How much of a live panel's edge is left at the bottom of a breath: it
/// stays a blue edge, as the receiver's light never goes dark.
const BREATH_FLOOR: f32 = 0.4;

/// [`panel`], its edge and its light at `breath` (0 = the bottom of a
/// breath, 1 = full; [`theme::breath`]). Only the edge and the light
/// change: what is in the panel stays as it is, so it reads the same at
/// any moment.
pub fn panel_lit(signal: Signal, breath: f32, p: &Palette, content: impl IntoElement) -> Div {
    let mut look = p.panel(signal);
    let level = BREATH_FLOOR + (1. - BREATH_FLOOR) * breath.clamp(0., 1.);
    if level < 1. {
        look.edge = (theme::mix(look.fill, look.edge.0, level), theme::mix(look.fill, look.edge.1, level));
        look.glow = look.glow.map(|c| c.opacity(level));
    }
    let mut shadows = vec![lift(p)];
    shadows.extend(look.glow.map(|c| glow(c, PANEL_GLOW)));
    div()
        .flex()
        .flex_col()
        .flex_none()
        .rounded(px(radius::PANEL))
        .p(px(PANEL_EDGE))
        // The edge is the panel's own background showing round its face:
        // that lets it run from a bright corner to a dim one.
        .bg(linear_gradient(135., linear_color_stop(look.edge.0, 0.), linear_color_stop(look.edge.1, 1.)))
        .shadow(shadows)
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .rounded(px(panel_inner_radius()))
                .bg(look.fill)
                .when_some(look.dots, |d, c| d.child(dots(c)))
                .child(content),
        )
}

pub fn panel_inner_radius() -> f32 {
    radius::PANEL - PANEL_EDGE
}

/// A field of fine dots, clear of the panel's corners. It is the ground of
/// the picture at the panel's top and fades out below it, so the text and
/// the controls further down stand on a plain surface.
fn dots(color: Hsla) -> impl IntoElement {
    const PITCH: f32 = 14.;
    const INSET: f32 = 13.;
    const D: f32 = 1.5;
    /// Where the fade starts and ends, as parts of the panel's height.
    const FADE: (f32, f32) = (0.24, 0.42);
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            let (nx, ny) = (((w - 2. * INSET) / PITCH).floor(), ((h - 2. * INSET) / PITCH).floor());
            if nx < 1. || ny < 1. {
                return;
            }
            let (x0, y0) = (f32::from(b.origin.x) + (w - nx * PITCH) / 2., f32::from(b.origin.y) + (h - ny * PITCH) / 2.);
            for j in 0..=ny as usize {
                let y = y0 + j as f32 * PITCH;
                let part = (y - f32::from(b.origin.y)) / h;
                let a = 1. - ((part - FADE.0) / (FADE.1 - FADE.0)).clamp(0., 1.);
                if a <= 0. {
                    break;
                }
                for i in 0..=nx as usize {
                    let x = x0 + i as f32 * PITCH;
                    window.paint_quad(fill(Bounds::new(point(px(x - D / 2.), px(y - D / 2.)), size(px(D), px(D))), color.opacity(a)).corner_radii(px(D / 2.)));
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A group of rows on the ground: the tools under the hero, a part of the
/// receiver view.
pub fn group(p: &Palette) -> Div {
    div().flex().flex_col().rounded(px(radius::GROUP)).bg(p.raised).border_1().border_color(p.hairline).shadow(vec![lift(p)])
}

/// A well: a surface sunk into a panel or a dialog (the route's two ends,
/// a preview, a list of steps).
pub fn well(p: &Palette) -> Div {
    div().rounded(px(radius::WELL)).bg(p.surface).border_1().border_color(p.hairline)
}

/// A notice standing on the ground between the panels: tinted the colour
/// of what it says, so it reads as one thing and not as loose text.
pub fn notice(signal: Signal, p: &Palette) -> Div {
    let look = p.panel(signal);
    div().px(px(14.)).py(px(12.)).rounded(px(radius::GROUP)).bg(look.fill).border_1().border_color(look.edge.1)
}

/// The width of the label column of a tool row, and the height of its
/// first line.
pub const TOOL_LABEL_W: f32 = 76.;
pub const TOOL_LINE_H: f32 = 28.;

/// The name of a tool, in the label column of its row.
pub fn tool_label(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .w(px(TOOL_LABEL_W))
        .h(px(TOOL_LINE_H))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text)
        .child(text.into())
}

/// Four signal bars; `None` = unknown (all dim).
pub fn signal_bars(level: Option<u8>, p: &Palette) -> Div {
    let lit = level.unwrap_or(0);
    div().flex().items_end().gap(px(2.)).h(px(12.)).children((1..=4u8).map(|i| {
        div()
            .w(px(3.))
            .h(px(3. + 3. * i as f32 - 1.))
            .rounded(px(1.))
            .bg(if i <= lit { p.text } else { p.cap_edge })
    }))
}

/// A lock lamp for the footer: lit = filled, off = hollow.
pub fn lamp(name: &'static str, on: Option<bool>, p: &Palette) -> Div {
    let lit = on == Some(true);
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .child(
            div()
                .size(px(7.))
                .rounded_full()
                .border_1()
                .border_color(if lit { p.text } else { p.cap_edge })
                .when(lit, |d| d.bg(p.text)),
        )
        .child(div().text_color(if lit { p.text } else { p.muted }).child(name))
}

/// The small title of a part: of a group in the receiver view, of a section
/// of the settings.
pub fn part_title(text: impl Into<SharedString>, p: &Palette) -> Div {
    div().text_size(px(size::SMALL)).font_weight(FontWeight::SEMIBOLD).text_color(p.muted).child(text.into())
}

/// The single hairline between sections.
pub fn hairline(p: &Palette) -> Div {
    div().h(px(1.)).w_full().bg(p.hairline)
}

/// The window's body: `content` scrolling up and down, with a pill at the
/// window's edge while more than `margin` of it is out of view. `margin` is
/// the bare ground under the last panel: with only that hidden there is
/// nothing to scroll to, and a pill the height of the window would say
/// there is.
pub fn scroll_body(id: &'static str, handle: &ScrollHandle, margin: f32, content: impl IntoElement) -> Div {
    let pill = PastMargin { handle: handle.clone(), margin: px(margin) };
    div()
        .relative()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(div().id(id).size_full().track_scroll(handle).overflow_y_scroll().child(content))
        .child(div().absolute().inset_0().child(Scrollbar::vertical(&pill).id((ElementId::from(id), "pill")).viewport_from_layout()))
}

/// A scroll handle, as its pill sees it: nothing to scroll while no more
/// than `margin` is out of view.
#[derive(Clone)]
struct PastMargin {
    handle: ScrollHandle,
    margin: Pixels,
}

impl ScrollbarHandle for PastMargin {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.handle.bounds()
    }
    fn offset(&self) -> Point<Pixels> {
        self.handle.offset()
    }
    fn set_offset(&self, offset: Point<Pixels>) {
        self.handle.set_offset(offset);
    }
    fn content_size(&self) -> Size<Pixels> {
        let view = self.handle.bounds().size;
        let more = self.handle.max_offset();
        size(view.width + more.x, view.height + if more.y > self.margin { more.y } else { px(0.) })
    }
}
