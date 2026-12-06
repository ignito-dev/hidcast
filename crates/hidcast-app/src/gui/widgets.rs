//! Small presentational pieces: keycaps, status dots, signal bars, lamps.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::theme::{self, Palette, size};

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

/// One keycap: `[Right ⌥]`.
pub fn keycap(label: impl Into<SharedString>, sz: CapSize, on: CapOn, p: &Palette) -> Div {
    let (bg, fg, edge) = match on {
        CapOn::Surface => (p.raised, p.text, p.cap_edge),
        CapOn::Control => (hsla(0., 0., 1., 0.42), theme::on_control(), theme::on_control().opacity(0.45)),
    };
    let (h, text, padx, radius) = match sz {
        CapSize::Small => (px(20.), px(size::SMALL), px(6.), px(5.)),
        CapSize::Large => (px(32.), px(size::HEADING), px(10.), px(7.)),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(h)
        .min_w(h)
        .px(padx)
        .rounded(radius)
        .bg(bg)
        .border_1()
        .border_b_2()
        .border_color(edge)
        .text_color(fg)
        .text_size(text)
        .font_weight(FontWeight::MEDIUM)
        .line_height(relative(1.))
        .child(label.into())
}

/// A row of keycaps with small gaps: `[Right ⌥][Right ⌥]`.
pub fn keycaps(keys: &[String], sz: CapSize, on: CapOn, p: &Palette) -> Div {
    let gap = if sz == CapSize::Large { px(6.) } else { px(3.) };
    div().flex().flex_none().items_center().gap(gap).children(keys.iter().map(|k| keycap(k.clone(), sz, on, p)))
}

/// A filled status dot.
pub fn dot(color: Hsla, d: f32) -> Div {
    div().flex_none().size(px(d)).rounded_full().bg(color)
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

/// Section heading (15 / 600).
pub fn heading(text: impl Into<SharedString>, p: &Palette) -> Div {
    div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(text.into())
}

/// The single hairline between sections.
pub fn hairline(p: &Palette) -> Div {
    div().h(px(1.)).w_full().bg(p.hairline)
}
