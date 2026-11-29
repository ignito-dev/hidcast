//! The hero: a route diagram showing where the keyboard and mouse go.
//!
//! ```text
//! Released:  [ This Mac ● ]  - - - - - - - -  [ HIDCast  ]
//! Captured:  [ This Mac ]  ━━━━━━━━━━━━━━━▶  [■ HIDCast ]   (amber)
//! Searching: [ This Mac ● ]  - - pulse - -  [ HIDCast  ]     (dashed outline)
//!                                             Receiver
//! Local:     [ This Mac ]  ─────────────  [ HIDCast  ]        (receiver view:
//!                                             Plugged in here   a USB cable)
//! ```
//!
//! The one orchestrated motion: the amber line flows toward the target on
//! capture and retracts on release (`flow` 0 → 1 → 0, driven by the view).
//! While captured, faint highlights travel along it; while searching, the
//! dashes pulse slowly. With reduced motion everything is drawn static.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{self, Palette, size};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RouteMode {
    Searching,
    Released,
    Captured,
    /// The receiver view: a dongle on this computer's USB. No Bluetooth
    /// route to show, just a short grey "cable".
    Local,
}

#[derive(Clone, Copy)]
pub struct Route {
    pub mode: RouteMode,
    /// Amber line extent, 0 (none) to 1 (reaches the target).
    pub flow: f32,
    /// Seconds, for the continuous motions.
    pub t: f32,
    pub reduced_motion: bool,
    pub link_ok: bool,
}

pub const NODE_H: f32 = 56.;

fn node(p: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .h(px(NODE_H))
        .min_w(px(136.))
        .px(px(18.))
        .rounded(px(10.))
        .border_1()
        .text_size(px(size::HEADING))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(p.raised)
        .border_color(p.hairline)
        .text_color(p.text)
}

/// The name (truncated if long) over a small label ("Receiver", or
/// "Searching…" / "Not found"), so a receiver called "HIDCast" never reads
/// as the app itself.
fn target_text(name: &str, label: &str, sub: Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(div().truncate().line_height(relative(1.15)).child(name.to_string()))
        .child(div().text_size(px(size::SMALL)).font_weight(FontWeight::NORMAL).line_height(relative(1.2)).text_color(sub).child(label.to_string()))
}

/// `label`: the target node's second line; `tip`: its tooltip (why the last
/// connection attempt failed).
pub fn route(r: Route, host: &str, target: &str, label: &str, tip: Option<String>, p: &Palette) -> Div {
    let captured = r.mode == RouteMode::Captured;
    let host_node = node(p).child(host.to_string()).when(!captured && r.mode != RouteMode::Local, |d| {
        // The input marker: green = here, and the link is OK.
        d.child(super::widgets::dot(if r.link_ok { theme::green() } else { p.cap_edge }, 8.))
    });
    let target_node = match r.mode {
        RouteMode::Captured => node(p)
            .bg(theme::amber())
            .border_color(theme::amber())
            .text_color(theme::on_amber())
            .child(div().flex_none().size(px(9.)).rounded(px(2.)).bg(theme::on_amber()))
            .child(target_text(target, label, theme::on_amber().opacity(0.72))),
        RouteMode::Searching => {
            node(p).border_dashed().border_color(p.cap_edge).bg(p.surface).text_color(p.muted).child(target_text(target, label, p.muted))
        }
        RouteMode::Released | RouteMode::Local => node(p).child(target_text(target, label, p.muted)),
    };
    let target_node = div()
        .id("target-node")
        .flex()
        .flex_none()
        .max_w(relative(0.46))
        .child(target_node.max_w_full())
        .when_some(tip, |d, tip| d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)));
    let p2 = *p;
    let line = canvas(|_, _, _| (), move |b, _, window, _| paint_line(b, r, &p2, window))
        .flex_1()
        .min_w(px(40.))
        .when(r.mode == RouteMode::Local, |c| c.max_w(px(96.)))
        .h(px(NODE_H));
    div().flex().items_center().w_full().child(host_node).child(line).child(target_node)
}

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

    // Plugged in here: a short solid "cable" with a plug at each end.
    if r.mode == RouteMode::Local {
        let (x0, x1) = (x0 - pad, x1 + pad);
        seg(window, x0, x1, y, 2., p.cap_edge);
        for x in [x0, x1 - 8.] {
            window.paint_quad(fill(Bounds::new(point(px(x), px(y - 4.)), size(px(8.), px(8.))), p.cap_edge).corner_radii(px(2.)));
        }
        return;
    }

    // Dashed rest line (released / searching), hidden under the amber line.
    if r.mode != RouteMode::Captured || flow < 1. {
        let (dash, gap) = (6., 6.);
        let (color, phase) = match r.mode {
            RouteMode::Searching => {
                let a = if motion { 0.45 + 0.55 * (0.5 + 0.5 * (r.t * 2.2).sin()) } else { 1. };
                (p.muted.opacity(a * 0.8), if motion { (r.t * 10.) % (dash + gap) } else { 0. })
            }
            _ => (p.cap_edge, 0.),
        };
        let mut x = x0 - (dash + gap) + phase;
        while x < x1 {
            let a = x.max(tip.max(x0));
            seg(window, a, (x + dash).min(x1), y, 2., color);
            x += dash + gap;
        }
    }

    // Amber line with its arrow head.
    if flow > 0. {
        let amber = theme::amber();
        let head = 9.;
        let end = (tip - head + 1.).max(x0);
        seg(window, x0, end, y, 3., amber);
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
                window.paint_path(path, amber);
            }
        }
    }
}
