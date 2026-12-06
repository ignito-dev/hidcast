//! "Pair a phone…": an invite for HIDCast on a phone to add a saved
//! receiver, in two steps so that one photo or screenshot never holds both
//! halves. First the QR code; "Next" takes it off the screen and shows the
//! code to type.
//!
//! The invite is the receiver's key, sealed: it stays valid for as long as
//! the receiver keeps that key, whatever happens to this dialog. The dialog
//! says so, and closes itself after [`OPEN_FOR`].

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::*;

use super::app::{HidcastView, Mode, mono_font};
use super::theme::{self, Palette, size};
use crate::controller::{UiCommand, copy};
use crate::qr::{QUIET, Qr};

/// An invite left on the screen is taken off it after this long.
const OPEN_FOR: Duration = Duration::from_secs(5 * 60);
/// One QR module (px): whole pixels, so the grid has no seams.
const MODULE: f32 = 5.;
/// The room kept for the QR code while it is being made (px).
const QR_ROOM: f32 = (41 + 2 * QUIET) as f32 * MODULE;

/// The open dialog.
pub struct PairDialog {
    /// Which opening this is: a timer or a close of an earlier one must not
    /// end this one.
    token: u64,
    /// Step two: the QR code is off the screen and the code shows.
    pub code_shown: bool,
    /// The drawn QR code, and the text it was made from.
    qr: Option<(String, Rc<Qr>)>,
}

impl HidcastView {
    /// Open the dialog for a saved receiver, on top of Settings.
    pub(super) fn open_pair_phone(&mut self, dev_id: u64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pair_token += 1;
        let token = self.pair_token;
        self.pairing = Some(PairDialog { token, code_shown: false, qr: None });
        self.cmd.send(UiCommand::PairPhone(dev_id));
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let (body, footer) = v.update(cx, |this, cx| this.pair_content(token, &p, cx));
            let v2 = view.clone();
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Pair a phone with “{name}”")))
                .child(body)
                // Esc, the close button, a click outside.
                .on_close(move |_, _, cx| {
                    let _ = v2.update(cx, |this, _| this.end_pairing(token));
                })
                .footer(footer)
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

    /// Body and footer for the step the dialog is at.
    fn pair_content(&mut self, token: u64, p: &Palette, cx: &mut Context<Self>) -> (AnyElement, AnyElement) {
        let view = cx.entity().downgrade();
        let close = move |id: &'static str, label: &'static str, primary: bool| {
            let v = view.clone();
            let b = Button::new(id).label(label).on_click(move |_, window, cx| {
                let _ = v.update(cx, |this, _| this.end_pairing(token));
                window.close_dialog(cx);
            });
            if primary { b.primary() } else { b }
        };
        let footer = |a: Button, b: Button| div().flex().justify_end().gap(px(8.)).child(a).child(b).into_any_element();
        let step = |shown: bool, id: &'static str, label: &'static str| {
            let v = cx.entity().downgrade();
            Button::new(id).label(label).on_click(move |_, window, cx| {
                let _ = v.update(cx, |this, cx| {
                    if let Some(d) = this.pairing.as_mut().filter(|d| d.token == token) {
                        d.code_shown = shown;
                    }
                    cx.notify();
                });
                window.refresh();
            })
        };
        let waiting = |text: &str| div().h(px(QR_ROOM)).flex().items_center().justify_center().text_color(p.muted).child(text.to_string());
        let column = || div().flex().flex_col().items_center().gap(px(14.));

        let invite = self.state.pairing.as_ref().and_then(|v| v.invite.clone());
        let name = self.state.pairing.as_ref().map(|v| v.name.clone()).unwrap_or_default();
        let invite = match invite {
            None => {
                let body = column().child(waiting("Preparing…")).into_any_element();
                return (body, footer(close("pair-cancel", "Cancel", false), step(true, "pair-next", "Next").primary().disabled(true)));
            }
            Some(Err(e)) => {
                let body = div().text_color(theme::red()).child(format!("The QR code could not be made: {e}.")).into_any_element();
                return (body, div().flex().justify_end().child(close("pair-close", "Close", true)).into_any_element());
            }
            Some(Ok(i)) => i,
        };
        let Some(dialog) = self.pairing.as_mut().filter(|d| d.token == token) else {
            return (div().into_any_element(), div().into_any_element());
        };
        if dialog.code_shown {
            let body = column()
                .py(px(22.))
                .child(div().font_family(mono_font()).text_size(px(34.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(invite.code.clone()))
                .child(div().child(copy::PAIR_CODE))
                .into_any_element();
            return (body, footer(step(false, "pair-back", "Back"), close("pair-done", "Done", true)));
        }
        if dialog.qr.as_ref().is_none_or(|(text, _)| *text != invite.qr_text) {
            dialog.qr = Qr::new(&invite.qr_text).ok().map(|q| (invite.qr_text.clone(), Rc::new(q)));
        }
        let code = match &dialog.qr {
            Some((_, q)) => qr_card(q.clone()).into_any_element(),
            None => waiting("The QR code could not be drawn.").into_any_element(),
        };
        let body = column()
            .child(code)
            .child(div().text_center().child(copy::PAIR_SCAN))
            .child(div().text_center().text_size(px(size::SMALL)).text_color(p.muted).child(copy::pair_warning(&name)))
            .into_any_element();
        (body, footer(close("pair-cancel", "Cancel", false), step(true, "pair-next", "Next").primary()))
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
