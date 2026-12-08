//! The hero: a route diagram showing where the keyboard and mouse go.
//!
//! ```text
//! Released:  [ This Mac ● ]  - - - - (B) - - - -  [ HIDCast  ]
//! Captured:  [ This Mac ]  ━━━━━━━ (B) ━━━━━━▶  [■ HIDCast ]   (blue)
//! Searching: [ This Mac ● ]  - - pulse (B) - -  [ HIDCast  ]   (dashed outline)
//!                                                Searching…
//! Local:     [ This Mac ]  ━━━━━━ (USB) ━━━━━━  [ HIDCast ]    (receiver view:
//!                                                            a USB cable)
//! ```
//!
//! The badge on the line says what carries it: the Bluetooth or the USB
//! symbol (Lucide's icons, like the rest of the app's).
//!
//! The one orchestrated motion: the blue line flows toward the target on
//! capture and retracts on release (`flow` 0 → 1 → 0, driven by the view).
//! While captured, faint highlights travel along it; while searching, the
//! dashes pulse slowly; on the receiver view's cable, soft highlights travel
//! to the dongle. With reduced motion everything is drawn static.

use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::assets;
use super::theme::{self, PanelLook, Palette, Signal, size};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RouteMode {
    Searching,
    Released,
    Captured,
    /// The receiver view: a dongle on this computer's USB. No Bluetooth
    /// route to show: a cable with the USB symbol on it ([`Cable`]).
    Local,
}

/// The cable's colour in the receiver view: what the dongle's own light
/// shows in that state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Cable {
    /// Nothing to say about it (not readable, no firmware for it).
    #[default]
    Grey,
    /// One of this computer's receivers, waiting to be used: amber.
    Ready,
    /// No key, or not this computer's: red. Also over Bluetooth, when the
    /// receiver refused the connection for that reason.
    NoKey,
}

#[derive(Clone, Copy)]
pub struct Route {
    pub mode: RouteMode,
    /// The control line's extent, 0 (none) to 1 (reaches the target).
    pub flow: f32,
    /// Seconds, for the continuous motions.
    pub t: f32,
    pub reduced_motion: bool,
    pub link_ok: bool,
    /// The receiver view's cable; over Bluetooth only [`Cable::NoKey`]
    /// means something.
    pub cable: Cable,
    /// What the panel the route is drawn on signals: its two ends are wells
    /// in that panel.
    pub signal: Signal,
}

/// The line's colour when it isn't the control line: green when linked,
/// the cable's colour in the receiver view, grey with no connection.
fn rest_color(r: Route, p: &Palette) -> Hsla {
    match (r.mode, r.cable) {
        (RouteMode::Local, Cable::Ready) => theme::amber(),
        (RouteMode::Local | RouteMode::Searching, Cable::NoKey) => theme::red(),
        (RouteMode::Released, _) if r.link_ok => theme::green(),
        _ => p.cap_edge,
    }
}

pub const NODE_H: f32 = 56.;

fn node(p: &Palette, look: &PanelLook) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .h(px(NODE_H))
        .min_w(px(136.))
        .px(px(18.))
        .rounded(px(theme::radius::WELL))
        .border_1()
        .text_size(px(size::HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        // A well in the panel the route sits on: one end of the route.
        .bg(look.well)
        .border_color(theme::mix(look.well, p.cap_edge, 0.45))
        .text_color(p.text)
}

/// The name (truncated if long), over a small label when there is one
/// ("Searching…", "Not found").
fn target_text(name: &str, label: &str, sub: Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(div().truncate().line_height(relative(1.15)).child(name.to_string()))
        .when(!label.is_empty(), |d| {
            d.child(div().text_size(px(size::SMALL)).font_weight(FontWeight::NORMAL).line_height(relative(1.2)).text_color(sub).child(label.to_string()))
        })
}

/// `label`: the target node's second line; `tip`: its tooltip (why the last
/// connection attempt failed).
pub fn route(r: Route, host: &str, target: &str, label: &str, tip: Option<String>, p: &Palette) -> Div {
    let captured = r.mode == RouteMode::Captured;
    let look = &p.panel(r.signal);
    let host_node = node(p, look).child(host.to_string()).when(!captured && r.mode != RouteMode::Local, |d| {
        // The input marker: green = here, and the link is OK.
        d.child(super::widgets::dot(if r.link_ok { theme::green() } else { p.cap_edge }, 8.))
    });
    let target_node = match r.mode {
        RouteMode::Captured => node(p, look)
            .bg(linear_gradient(180., linear_color_stop(theme::mix(theme::control(), theme::on_control(), 0.12), 0.), linear_color_stop(theme::control(), 1.)))
            .border_color(theme::mix(theme::control(), theme::on_control(), 0.28))
            .text_color(theme::on_control())
            // Lit: where the keyboard and mouse are now.
            .shadow(vec![super::widgets::glow(p.accent.opacity(if p.dark { 0.5 } else { 0.35 }), 12.)])
            .child(div().flex_none().size(px(9.)).rounded(px(2.)).bg(theme::on_control()))
            .child(target_text(target, label, theme::on_control().opacity(0.8))),
        RouteMode::Searching => {
            node(p, look).border_dashed().border_color(p.cap_edge).bg(transparent_black()).text_color(p.muted).child(target_text(target, label, p.muted))
        }
        RouteMode::Released | RouteMode::Local => node(p, look).child(target_text(target, label, p.muted)),
    };
    let target_node = div()
        .id("target-node")
        .flex()
        .flex_none()
        .max_w(relative(0.46))
        .child(target_node.max_w_full())
        .when_some(tip, |d, tip| d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)));
    let p2 = *p;
    let line = canvas(|_, _, _| (), move |b, _, window, _| paint_line(b, r, &p2, window));
    // What carries it, on a badge in the middle of the line: the USB symbol
    // for a dongle plugged in here, Bluetooth otherwise. In the line's
    // colour, faint while there is no connection.
    let rest = rest_color(r, p);
    let coloured = rest != p.cap_edge;
    let (icon, edge, ink) = match r.mode {
        RouteMode::Local => (assets::ICON_USB, rest, if coloured { rest } else { p.muted }),
        RouteMode::Released => (assets::ICON_BLUETOOTH, rest, if coloured { rest } else { p.muted }),
        RouteMode::Searching if coloured => (assets::ICON_BLUETOOTH, rest, rest),
        RouteMode::Searching => (assets::ICON_BLUETOOTH, p.hairline, p.muted.opacity(0.6)),
        RouteMode::Captured => (assets::ICON_BLUETOOTH, theme::control(), theme::control()),
    };
    let badge = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(BADGE))
        .rounded_full()
        .border_1()
        .border_color(edge)
        // The panel's own colour: it hides the line passing under it.
        .bg(look.fill)
        .child(Icon::empty().path(icon).size(px(16.)).text_color(ink));
    let line = div()
        .relative()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .min_w(px(64.))
        .h(px(NODE_H))
        .child(line.absolute().top_0().left_0().size_full())
        .child(badge);
    div().flex().items_center().w_full().child(host_node).child(line).child(target_node)
}

/// The badge's diameter.
const BADGE: f32 = 30.;

fn seg(window: &mut Window, x0: f32, x1: f32, y: f32, th: f32, color: Hsla) {
    if x1 <= x0 {
        return;
    }
    window.paint_quad(
        fill(Bounds::new(point(px(x0), px(y - th / 2.)), size(px(x1 - x0), px(th))), color).corner_radii(px(th / 2.)),
    );
}

fn paint_line(b: Bounds<Pixels>, r: Route, p: &Palette, window: &mut Window) {
    let pad = 10.;
    let x0 = f32::from(b.origin.x) + pad;
    let x1 = f32::from(b.origin.x + b.size.width) - pad;
    let y = f32::from(b.origin.y) + f32::from(b.size.height) / 2.;
    let flow = r.flow.clamp(0., 1.);
    let tip = x0 + (x1 - x0) * flow;
    let motion = !r.reduced_motion;

    // Plugged in here: a solid cable with a plug at each end. Soft
    // highlights travel along it to the dongle (the badge in the middle
    // covers them as they pass).
    if r.mode == RouteMode::Local {
        let (x0, x1) = (x0 - pad, x1 + pad);
        let color = rest_color(r, p);
        let coloured = r.cable != Cable::Grey;
        seg(window, x0, x1, y, 2., if coloured { color.opacity(0.55) } else { color });
        if motion {
            let (step, len) = (34., 10.);
            let mut x = x0 + (r.t * 26.) % step - step;
            while x < x1 {
                seg(window, x.max(x0), (x + len).min(x1), y, 2., if coloured { color } else { p.muted.opacity(0.55) });
                x += step;
            }
        }
        for x in [x0, x1 - 8.] {
            window.paint_quad(fill(Bounds::new(point(px(x), px(y - 4.)), size(px(8.), px(8.))), color).corner_radii(px(2.)));
        }
        return;
    }

    // Dashed rest line (released / searching), hidden under the control line.
    if r.mode != RouteMode::Captured || flow < 1. {
        let (dash, gap) = (6., 6.);
        let (color, phase) = match r.mode {
            RouteMode::Searching => {
                let a = if motion { 0.45 + 0.55 * (0.5 + 0.5 * (r.t * 2.2).sin()) } else { 1. };
                let base = if r.cable == Cable::NoKey { theme::red() } else { p.muted };
                (base.opacity(a * 0.8), if motion { (r.t * 10.) % (dash + gap) } else { 0. })
            }
            _ => (rest_color(r, p), 0.),
        };
        let mut x = x0 - (dash + gap) + phase;
        while x < x1 {
            let a = x.max(tip.max(x0));
            seg(window, a, (x + dash).min(x1), y, 2., color);
            x += dash + gap;
        }
    }

    // The control line with its arrow head.
    if flow > 0. {
        let line = theme::control();
        let head = 9.;
        let end = (tip - head + 1.).max(x0);
        seg(window, x0, end, y, 3., line);
        // Travelling highlights.
        if r.mode == RouteMode::Captured && motion && flow >= 1. {
            let step = 22.;
            let mut x = x0 + (r.t * 36.) % step - step;
            while x < end {
                let a = x.max(x0);
                let e = (x + 7.).min(end);
                seg(window, a, e, y, 3., hsla(0., 0., 1., 0.38));
                x += step;
            }
        }
        if tip - x0 > head {
            let mut pb = PathBuilder::fill();
            pb.move_to(point(px(tip - head), px(y - 6.)));
            pb.line_to(point(px(tip), px(y)));
            pb.line_to(point(px(tip - head), px(y + 6.)));
            pb.close();
            if let Ok(path) = pb.build() {
                window.paint_path(path, line);
            }
        }
    }
}
