//! The overlay: a small pill at the top centre of the main display, always
//! on top, never focused, click-through where the OS allows (see
//! `native.rs`).
//!
//! - Blue while captured / command layer:
//!   "Controlling the HIDCast receiver. Return control: [Right ⌥][Right ⌥] [Esc]"
//!   (red, with what is happening, while the link is down).
//! - An alert for a few seconds, green or red: control returned (and why,
//!   when nobody asked for it), the connection was lost or is there again.
//!   Its window is only as wide as the pill: where the window can't be
//!   click-through, nothing else is covered.

use gpui_kit::*;

use super::app::HidcastView;
use super::theme::{self, Palette, size};
use super::widgets::{CapOn, CapSize, keycap, keycaps};
use crate::controller::copy::{PillAlert, Tone};
use crate::controller::{Phase, UiState, banner, copy};

pub const W: f32 = 760.;
pub const H: f32 = 52.;

/// The window width for an alert: the pill fills it. An estimate from the
/// text's length, on the generous side (the text is centred in the pill,
/// and cut with an ellipsis should it ever not fit).
pub fn alert_width(a: &PillAlert) -> f32 {
    (a.text.chars().count() as f32 * 7. + 56.).clamp(200., W)
}

pub struct OverlayView {
    main: Option<Entity<HidcastView>>,
    /// Canned state (shots).
    state: Option<(UiState, Option<PillAlert>)>,
    _sub: Option<Subscription>,
}

impl OverlayView {
    pub fn following(main: Entity<HidcastView>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&main, |_, _, cx| cx.notify());
        OverlayView { main: Some(main), state: None, _sub: Some(sub) }
    }
    #[allow(dead_code)]
    pub fn canned(state: UiState, alert: Option<PillAlert>) -> Self {
        OverlayView { main: None, state: Some((state, alert)), _sub: None }
    }
}

/// Open the overlay window for `main`'s state, `width` wide.
pub fn open(main: Entity<HidcastView>, width: f32, cx: &mut App) -> Option<WindowHandle<OverlayView>> {
    let display = cx.primary_display();
    let (full, visible) = display.as_ref().map(|d| (d.bounds(), d.visible_bounds())).unwrap_or_default();
    // Display-local position: centred, just under the menu bar / top edge.
    let top = (visible.origin.y - full.origin.y) + px(8.);
    let x = (full.size.width - px(width)) / 2.;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(x.max(px(0.)), top), size(px(width), px(H))))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: display.map(|d| d.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("hidcast".into()),
        ..Default::default()
    };
    let mut bare = None;
    let handle = cx
        .open_window(opts, |window, cx| {
            super::native::click_through(window);
            bare = Some(super::native::bare(window));
            cx.new(|cx| OverlayView::following(main, cx))
        })
        .map_err(|e| log::warn!("overlay window: {e:#}"))
        .ok();
    // Once GPUI is done opening it (see `native::bare`).
    if let (Some(_), Some(bare)) = (&handle, bare) {
        cx.spawn(async move |_| bare()).detach();
    }
    handle
}

impl Render for OverlayView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (s, alert) = match (&self.state, &self.main) {
            (Some(s), _) => s.clone(),
            (None, Some(m)) => {
                let m = m.read(cx);
                (m.state.clone(), m.alert())
            }
            _ => Default::default(),
        };
        div().size_full().flex().items_center().justify_center().child(pill(&s, alert.as_ref(), &Palette::get(cx)))
    }
}

/// The pill's shape, in `bg`: lit from above, with a fine bright edge, as
/// the live panel in the window.
fn shape(bg: Hsla) -> Div {
    let white = theme::on_control();
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(40.))
        .px(px(16.))
        .rounded_full()
        .bg(linear_gradient(180., linear_color_stop(theme::mix(bg, white, 0.13), 0.), linear_color_stop(bg, 1.)))
        .border_1()
        .border_color(theme::mix(bg, white, 0.3))
        .text_color(theme::on_control())
        .text_size(px(size::BODY))
        .font_weight(FontWeight::SEMIBOLD)
}

pub fn pill(s: &UiState, alert: Option<&PillAlert>, p: &Palette) -> Div {
    // In control: the blue pill, whatever was said before.
    if !banner::is_captured(&s.phase) {
        let Some(a) = alert else { return div() };
        let bg = if a.tone == Tone::Problem { theme::red() } else { theme::green() };
        return shape(bg).w_full().justify_center().child(div().truncate().child(a.text.clone()));
    }
    // The link dropped: control is about to come back.
    if let Some(what) = copy::overlay_problem(s) {
        return shape(theme::red()).child(what);
    }
    let Some(lead) = copy::overlay_lead(s) else { return div() };
    let mut d = shape(theme::control())
        .font_weight(FontWeight::NORMAL)
        .child(div().size(px(9.)).rounded(px(2.)).bg(theme::on_control()))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(lead));
    if s.phase == Phase::CommandLayer {
        for (k, what) in copy::command_keys(s) {
            d = d.child(div().flex().items_center().gap(px(5.)).child(keycap(k, CapSize::Small, CapOn::Control, p)).child(what));
        }
    } else {
        d = d.child(keycaps(&s.hotkey_caps.keys, CapSize::Small, CapOn::Control, p)).child(keycap("Esc", CapSize::Small, CapOn::Control, p));
    }
    d
}
