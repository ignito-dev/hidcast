//! "Pair a phone…": the QR code that HIDCast on a phone scans to add a
//! saved receiver. Opened from the settings, and from the view of a
//! receiver plugged into this computer.
//!
//! The QR code is the receiver's key: it stays valid for as long as the
//! receiver keeps that key, whatever happens to this dialog. The dialog
//! says so, and closes itself after [`OPEN_FOR`].
//!
//! While it is open this computer keeps off the receiver, so the phone can
//! connect as soon as it has scanned (the controller does that, and says so
//! in [`PairingView`](crate::controller::PairingView)). When the receiver
//! is plugged in here and reports that a phone connected, the QR code makes
//! way for that news.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, WindowExt as _};
use gpui_kit::*;

use super::app::{HidcastView, Mode};
use super::theme::{self, Palette, size};
use crate::controller::{UiCommand, copy};
use crate::qr::{QUIET, Qr};

/// An invite left on the screen is taken off it after this long.
const OPEN_FOR: Duration = Duration::from_secs(5 * 60);
/// One QR module (px): whole pixels, so the grid has no seams.
const MODULE: f32 = 5.;
/// The room kept for the QR code until the controller has made it (px).
const QR_ROOM: f32 = (41 + 2 * QUIET) as f32 * MODULE;

/// The open dialog.
pub struct PairDialog {
    /// Which opening this is: a timer or a close of an earlier one must not
    /// end this one.
    token: u64,
    /// The drawn QR code, and the text it was made from.
    qr: Option<(String, Option<Rc<Qr>>)>,
}

impl HidcastView {
    /// Open the dialog for a saved receiver, on top of whatever is showing.
    pub(super) fn open_pair_phone(&mut self, dev_id: u64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pair_token += 1;
        let token = self.pair_token;
        self.pairing = Some(PairDialog { token, qr: None });
        self.cmd.send(UiCommand::PairPhone(dev_id));
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let body = v.update(cx, |this, _| this.pair_body(token, &p));
            let (v2, v3) = (view.clone(), view.clone());
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Pair a phone with “{name}”")))
                .child(body)
                // Esc, the close button, a click outside.
                .on_close(move |_, _, cx| {
                    let _ = v2.update(cx, |this, _| this.end_pairing(token));
                })
                .footer(div().flex().justify_end().child(Button::new("pair-done").primary().label("Done").on_click(move |_, window, cx| {
                    let _ = v3.update(cx, |this, _| this.end_pairing(token));
                    window.close_dialog(cx);
                })))
        });
        if self.mode == Mode::Shot {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(OPEN_FOR).await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Nothing opens on top of this dialog, so it is the newest.
                if this.end_pairing(token) {
                    window.close_dialog(cx);
                }
            });
        })
        .detach();
    }

    /// The dialog went: forget the invite. `false`: it was gone already.
    fn end_pairing(&mut self, token: u64) -> bool {
        if self.pairing.as_ref().is_none_or(|d| d.token != token) {
            return false;
        }
        self.pairing = None;
        if self.mode != Mode::Live {
            self.state.pairing = None;
        }
        self.cmd.send(UiCommand::EndPairing);
        true
    }

    fn pair_body(&mut self, token: u64, p: &Palette) -> AnyElement {
        let room = |text: &str, color: Hsla| div().h(px(QR_ROOM)).flex().items_center().justify_center().text_color(color).child(text.to_string());
        let column = div().flex().flex_col().items_center().gap(px(14.));
        let platform = self.state.platform;
        let (Some(view), Some(dialog)) = (self.state.pairing.clone(), self.pairing.as_mut().filter(|d| d.token == token)) else {
            // The controller answers within a frame or two.
            return column.child(room("", p.muted)).into_any_element();
        };
        let name = view.name;
        // A phone connected: the QR code has done its work. The news takes
        // its place, at its size, so the dialog doesn't jump.
        let Some(text) = view.invite.map(|i| i.0).filter(|_| !view.connected) else {
            dialog.qr = None;
            let news = div()
                .h(px(QR_ROOM))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(Icon::new(IconName::CircleCheck).size(px(44.)).text_color(theme::green()))
                .child(div().text_size(px(size::TITLE)).font_weight(FontWeight::SEMIBOLD).child(copy::PAIR_CONNECTED));
            return column.child(news).child(div().text_center().text_color(p.muted).child(copy::pair_connected(&name, platform))).into_any_element();
        };
        if dialog.qr.as_ref().is_none_or(|(made_from, _)| *made_from != text) {
            dialog.qr = Some((text.clone(), Qr::new(&text).ok().map(Rc::new)));
        }
        let code = match dialog.qr.as_ref().and_then(|(_, q)| q.clone()) {
            Some(q) => qr_card(q).into_any_element(),
            None => room("The QR code could not be drawn.", theme::red()).into_any_element(),
        };
        column
            .child(code)
            .child(div().text_center().child(copy::PAIR_SCAN))
            .children(view.link_paused.then(|| div().text_center().text_size(px(size::SMALL)).text_color(p.muted).child(copy::pair_paused(platform))))
            .child(div().text_center().text_size(px(size::SMALL)).text_color(p.muted).child(copy::pair_warning(&name)))
            .into_any_element()
    }
}

/// The QR code, black on a white card whatever the theme: that is what a
/// scanner reads best.
fn qr_card(qr: Rc<Qr>) -> Div {
    let side = (qr.width() + 2 * QUIET) as f32 * MODULE;
    let paint = canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |m: usize| px((m + QUIET) as f32 * MODULE);
            for (x, y, n) in qr.runs() {
                let origin = point(b.origin.x + at(x), b.origin.y + at(y));
                window.paint_quad(fill(Bounds::new(origin, gpui_kit::size(px(n as f32 * MODULE), px(MODULE))), black()));
            }
        },
    )
    .size_full();
    div().flex_none().size(px(side)).rounded(px(10.)).bg(white()).child(paint)
}
