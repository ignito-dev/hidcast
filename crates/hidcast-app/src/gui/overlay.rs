//! The captured overlay: a small blue pill at the top centre of the main
//! display, always on top, never focused, click-through where the OS allows
//! (see `native.rs`). Shown only while captured / command layer.
//!
//! "Controlling the HIDCast receiver. Return control: [Right ⌥][Right ⌥] [Esc]"

use gpui_kit::*;

use super::app::HidcastView;
use super::theme::{self, Palette, size};
use super::widgets::{CapOn, CapSize, keycap, keycaps};
use crate::controller::{Phase, UiState, copy};

pub const W: f32 = 760.;
pub const H: f32 = 52.;

pub struct OverlayView {
    main: Option<Entity<HidcastView>>,
    /// Canned state (shots).
    state: Option<UiState>,
    _sub: Option<Subscription>,
}

impl OverlayView {
    pub fn following(main: Entity<HidcastView>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&main, |_, _, cx| cx.notify());
        OverlayView { main: Some(main), state: None, _sub: Some(sub) }
    }
    #[allow(dead_code)]
    pub fn canned(state: UiState) -> Self {
        OverlayView { main: None, state: Some(state), _sub: None }
    }
}

/// Open the overlay window for `main`'s state.
pub fn open(main: Entity<HidcastView>, cx: &mut App) -> Option<WindowHandle<OverlayView>> {
    let display = cx.primary_display();
    let (full, visible) = display.as_ref().map(|d| (d.bounds(), d.visible_bounds())).unwrap_or_default();
    // Display-local position: centred, just under the menu bar / top edge.
    let top = (visible.origin.y - full.origin.y) + px(8.);
    let x = (full.size.width - px(W)) / 2.;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(x.max(px(0.)), top), size(px(W), px(H))))),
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
        let s = match (&self.state, &self.main) {
            (Some(s), _) => s.clone(),
            (None, Some(m)) => m.read(cx).state.clone(),
            _ => UiState::default(),
        };
        div().size_full().flex().items_center().justify_center().child(pill(&s, &Palette::get(cx)))
    }
}

pub fn pill(s: &UiState, p: &Palette) -> impl IntoElement {
    let Some(lead) = copy::overlay_lead(s) else { return div() };
    let mut d = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(40.))
        .px(px(16.))
        .rounded_full()
        .bg(theme::control())
        .text_color(theme::on_control())
        .text_size(px(size::BODY))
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
