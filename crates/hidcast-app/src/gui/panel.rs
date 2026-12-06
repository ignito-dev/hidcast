//! The "receiver on USB" view: a HIDCast dongle plugged into THIS computer
//! replaces the remote-control window. Set up a new one, update or manage a
//! known one, re-key one from another computer, and show a setup / update
//! in progress. Calm styling, no amber.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hidcast_link::Layout;

use super::app::{HidcastView, TargetSettings};
use super::route::{self, Route, RouteMode};
use super::theme::{self, Palette, size};
use super::widgets;
use crate::controller::local::{self, LocalDevice, LocalJobView, LocalKind, UpdatePath};
use crate::controller::{UiCommand, UiState, copy, usb_view};

pub const LAYOUTS: [Layout; 3] = [Layout::EnUs, Layout::EnGb, Layout::EnGbMac];

/// One label / value row.
fn row(label: &str, value: impl IntoElement, p: &Palette) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(12.))
        .min_h(px(22.))
        .child(div().w(px(132.)).flex_none().text_color(p.muted).child(label.to_string()))
        .child(div().flex_1().min_w_0().child(value))
}

fn note(icon: IconName, color: Hsla, text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .child(div().pt(px(1.)).child(Icon::new(icon).size(px(15.)).text_color(color)))
        // `min_w_0`: let a long text wrap instead of running out of the window.
        .child(div().flex_1().min_w_0().text_color(p.text).child(text.into()))
}

/// Something to do by hand before anything else here works: a raised card
/// with its own title, so it isn't read as one more line of details.
fn callout(title: &'static str, text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(12.))
        .p(px(14.))
        .rounded(px(10.))
        .border_1()
        .border_color(p.cap_edge)
        .bg(p.raised)
        .child(div().pt(px(2.)).child(Icon::new(IconName::CircleAlert).size(px(18.)).text_color(p.text)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(p.muted).child(text.into())),
        )
}

/// The receiver view's fixed intro (px): illustration, heading, sentence.
/// The same height in every state, so the body never moves.
pub mod intro {
    pub const TOP: f32 = 16.;
    pub const ROUTE: f32 = super::super::route::NODE_H;
    pub const HEADING_GAP: f32 = 24.;
    pub const HEADING: f32 = 30.;
    pub const SENTENCE_GAP: f32 = 4.;
    /// Two lines.
    pub const SENTENCE: f32 = 40.;
    pub const BOTTOM: f32 = 18.;
    pub const H: f32 = TOP + ROUTE + HEADING_GAP + HEADING + SENTENCE_GAP + SENTENCE + BOTTOM;
}

/// A small section title over a group of rows.
fn section(title: &str, p: &Palette) -> Div {
    div().text_size(px(size::SMALL)).font_weight(FontWeight::SEMIBOLD).text_color(p.muted).child(title.to_string())
}

impl HidcastView {
    /// The whole window body while a dongle is plugged into this computer.
    pub(super) fn usb_view(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (name, label) = usb_view::node(s);
        let hd = usb_view::heading(s);
        let r = Route { mode: RouteMode::Local, flow: 0., t: 0., reduced_motion: true, link_ok: false };
        let intro = div()
            .id("usb-intro")
            .flex()
            .flex_col()
            .flex_none()
            .h(px(intro::H))
            .overflow_hidden()
            .pt(px(intro::TOP))
            .child(div().flex_none().h(px(intro::ROUTE)).child(route::route(r, copy::host_title(s.platform), &name, label, None, p)))
            .child(
                div()
                    .flex_none()
                    .h(px(intro::HEADING))
                    .mt(px(intro::HEADING_GAP))
                    .text_size(px(size::TITLE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(intro::HEADING))
                    .truncate()
                    .child(hd.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(intro::SENTENCE))
                    .mt(px(intro::SENTENCE_GAP))
                    .line_height(px(intro::SENTENCE / 2.))
                    .line_clamp(2)
                    .text_color(if hd.problem { theme::red() } else { p.muted })
                    .children(hd.sentence.clone()),
            );
        let body: AnyElement = match (&s.local_job, &s.local_device) {
            (Some(j), _) => self.job(j, p).into_any_element(),
            (None, Some(d)) => self.device(d, s, p, window, cx).into_any_element(),
            (None, None) => div().into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .px(px(28.))
            .pb(px(28.))
            .child(intro)
            .child(widgets::hairline(p))
            .child(div().pt(px(22.)).child(body))
    }

    fn job(&self, j: &LocalJobView, p: &Palette) -> Div {
        let cmd = self.cmd.clone();
        let mut col = div().flex().flex_col().gap(px(12.));
        match &j.outcome {
            None => {
                let f = j.percent.map(|p| p as f32 / 100.);
                col = col.child(div().text_color(p.text).child(j.step.clone())).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div().flex_1().h(px(8.)).rounded_full().bg(p.hairline).child(
                                div().h_full().rounded_full().bg(p.text).when_some(f, |d, f| d.w(relative(f))).when(f.is_none(), |d| d.w(relative(0.)).opacity(0.)),
                            ),
                        )
                        .child(
                            div()
                                .w(px(40.))
                                .text_size(px(size::SMALL))
                                .text_color(p.muted)
                                .font_features(theme::tabular())
                                .child(f.map(|f| format!("{:.0}%", f * 100.)).unwrap_or_default()),
                        ),
                );
            }
            Some(r) => {
                let (icon, color, text) = match r {
                    Ok(m) => (IconName::CircleCheck, theme::green(), m.trim_start_matches("Done. ").to_string()),
                    Err(e) => (IconName::CircleAlert, theme::red(), e.clone()),
                };
                let text = if r.is_ok() && j.kind == local::LocalJobKind::SetUp { "Its key is saved on this computer.".to_string() } else { text };
                col = col.child(note(icon, color, text, p)).child(
                    div().flex().mt(px(6.)).child(Button::new("job-ok").outline().label("OK").on_click(move |_, _, _| cmd.send(UiCommand::DismissLocalJob))),
                );
            }
        }
        col
    }

    /// The name field, (re)filled with `default` whenever that changes.
    fn name_field(&mut self, default: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if self.name_for.as_deref() != Some(default) || self.name_input.is_none() {
            let d = default.to_string();
            self.name_input = Some(cx.new(|cx| InputState::new(window, cx).default_value(d)));
            self.name_for = Some(default.to_string());
        }
        self.name_input.clone().expect("set")
    }

    pub(super) fn layout_menu(&self, id: &'static str, current: Layout, on_pick: impl Fn(Layout, &mut App) + 'static) -> impl IntoElement {
        let pick = std::rc::Rc::new(on_pick);
        Button::new(id).outline().small().dropdown_caret(true).label(current.name()).dropdown_menu(move |mut menu, _, _| {
            for l in LAYOUTS {
                let pk = pick.clone();
                menu = menu.item(PopupMenuItem::new(layout_label(l)).checked(l == current).on_click(move |_, _, cx| pk(l, cx)));
            }
            menu
        })
    }

    /// Name + layout fields and the (primary, large) setup button.
    fn setup_form(&mut self, d: &LocalDevice, button: String, warn: bool, enabled: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &Palette::get(cx);
        let input = self.name_field(&d.default_name, window, cx);
        let layout = self.setup_layout;
        let view = cx.entity().downgrade();
        let pick = self.layout_menu("setup-layout", layout, move |l, cx| {
            let _ = view.update(cx, |v, cx| {
                v.setup_layout = l;
                cx.notify();
            });
        });
        let cmd = self.cmd.clone();
        let inp = input.clone();
        let view = cx.entity().downgrade();
        let go = Button::new("setup-go").primary().large().min_w(px(180.)).label(button).disabled(!enabled).on_click(move |_, window, cx| {
            let name = inp.read(cx).value().to_string();
            if warn {
                let _ = view.update(cx, |v, cx| v.confirm_replace(name.clone(), layout, window, cx));
            } else {
                cmd.send(UiCommand::SetUpLocal { name, layout });
            }
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(row("Name", div().w(px(220.)).child(Input::new(&input).aria_label("Receiver name")), p))
            .child(row("Target keyboard", div().flex().child(pick), p))
            .child(div().flex().mt(px(10.)).child(go))
    }

    /// A receiver from another computer: name and layout, then the two
    /// things to do with it. Keeping its key is the main one; a new key is
    /// the other, with what it costs said next to it.
    fn adopt_form(&mut self, d: &LocalDevice, host: &str, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &Palette::get(cx);
        let input = self.name_field(&d.default_name, window, cx);
        let layout = self.setup_layout;
        let view = cx.entity().downgrade();
        let pick = self.layout_menu("setup-layout", layout, move |l, cx| {
            let _ = view.update(cx, |v, cx| {
                v.setup_layout = l;
                cx.notify();
            });
        });
        let enabled = d.can_write();
        let (cmd, inp) = (self.cmd.clone(), input.clone());
        let keep = Button::new("adopt-go").primary().large().min_w(px(180.)).label(format!("Use it on {host} too")).disabled(!enabled).on_click(
            move |_, _, cx| {
                let name = inp.read(cx).value().to_string();
                cmd.send(UiCommand::AdoptLocal { name, layout });
            },
        );
        let (view, inp) = (cx.entity().downgrade(), input.clone());
        let again = Button::new("setup-again").outline().small().label("Set up again…").disabled(!enabled).on_click(move |_, window, cx| {
            let name = inp.read(cx).value().to_string();
            let _ = view.update(cx, |v, cx| v.confirm_replace(name, layout, window, cx));
        });
        let small = |text: &'static str| div().text_size(px(size::SMALL)).text_color(p.muted).child(text);
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(row("Name", div().w(px(220.)).child(Input::new(&input).aria_label("Receiver name")), p))
            .child(row("Target keyboard", div().flex().child(pick), p))
            .child(div().flex().mt(px(10.)).child(keep))
            .child(small(local::ADOPT_WHAT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .mt(px(12.))
                    .pt(px(18.))
                    .border_t_1()
                    .border_color(p.hairline)
                    .child(small(local::NEW_KEY_INSTEAD))
                    .child(div().flex().child(again)),
            )
    }

    /// One of this computer's receivers, in update mode: update it, or
    /// give it a new key.
    fn boot_known(&mut self, d: &LocalDevice, p: &Palette, cx: &mut Context<Self>) -> Div {
        let cmd = self.cmd.clone();
        let update = Button::new("update").primary().large().min_w(px(180.)).label("Update firmware").disabled(!d.can_write()).on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal));
        let view = cx.entity().downgrade();
        let (name, layout) = (d.name.clone().unwrap_or_default(), d.layout.unwrap_or_default());
        let replace = Button::new("replace-key").outline().small().label("Replace key…").disabled(!d.can_write()).on_click(move |_, window, cx| {
            let n = name.clone();
            let _ = view.update(cx, |v, cx| v.confirm_replace(n, layout, window, cx));
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().flex().child(update))
            .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(local::UPDATE_KEEPS_KEY))
            .child(div().flex().mt(px(8.)).child(replace))
    }

    fn device(&mut self, d: &LocalDevice, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let host = copy::host(s.platform);
        let no_fw = d.bundled.is_none();
        let fw_missing = || note(IconName::Info, p.muted, "This version of HIDCast has no firmware for this board, so it can't set it up or update it.", p);
        // Above everything that would write it.
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(22.))
            .when(d.bundled_is_dev(), |c| c.child(note(IconName::TriangleAlert, theme::red(), local::DEV_FIRMWARE_WARNING, p)));
        match &d.kind {
            LocalKind::New(kind) => {
                col = col
                    .when(no_fw, |c| c.child(fw_missing()))
                    .child(self.setup_form(d, "Set up receiver".into(), false, d.can_write(), window, cx))
                    .child(self.fw_rows(d, p));
                if *kind == local::BootloaderKind::Uf2 && d.can_write() {
                    let cmd = self.cmd.clone();
                    col = col.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .pt(px(18.))
                            .border_t_1()
                            .border_color(p.hairline)
                            .child(div().text_size(px(size::SMALL)).text_color(p.muted).child("Already a HIDCast receiver? Update it and keep its key."))
                            .child(div().flex().child(
                                Button::new("update-only").outline().small().label("Update firmware only").on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal)),
                            )),
                    );
                }
            }
            LocalKind::Known => col = self.known(col, d, s, p, cx),
            LocalKind::BootKnown => {
                col = col.when(no_fw, |c| c.child(fw_missing())).child(self.boot_known(d, p, cx)).child(self.fw_rows(d, p));
            }
            LocalKind::BootOther => {
                col = col.when(no_fw, |c| c.child(fw_missing())).child(self.adopt_form(d, host, window, cx)).child(self.fw_rows(d, p));
            }
            LocalKind::UnknownKey | LocalKind::NoKey => {
                let other = d.kind == LocalKind::UnknownKey;
                let manual = d.update_path == UpdatePath::Manual;
                col = col.when(no_fw, |c| c.child(fw_missing()));
                // The form can't be used until the receiver is in update
                // mode, and comes back then (`LocalKind::New`): until then
                // the one thing to do stands alone.
                col = if manual {
                    col.child(callout(local::BUTTON_TITLE, if other { local::BUTTON_THEN_CHOOSE } else { local::BUTTON_THEN_SET_UP }, p))
                } else if other {
                    // It can be restarted in update mode from here
                    // (development firmware): the same two choices.
                    col.child(self.adopt_form(d, host, window, cx))
                } else {
                    col.child(self.setup_form(d, "Set up receiver".into(), false, d.can_write(), window, cx))
                };
                col = col.child(self.fw_rows(d, p));
            }
            LocalKind::UnsupportedBoard | LocalKind::Unreadable(_) => {
                col = col.child(div().text_color(p.muted).child(d.summary.clone()));
            }
        }
        if let Some(c) = &d.conflict {
            // Why the buttons above are off, and what to do about it.
            col = col.child(note(IconName::TriangleAlert, theme::red(), c.message(), p));
        } else if d.others > 0 {
            col = col.child(div().text_size(px(size::SMALL)).text_color(p.muted).child(format!(
                "{} more plugged in. Unplug the others to manage them one at a time.",
                d.others
            )));
        }
        col
    }

    /// "Firmware": what runs, what the app bundles, the last restart.
    fn fw_rows(&self, d: &LocalDevice, p: &Palette) -> Div {
        let mut rows = div().flex().flex_col().gap(px(6.)).child(section("Firmware", p));
        if let Some(fw) = d.fw_text() {
            rows = rows.child(row("On the receiver", fw, p));
        }
        rows = rows.child(row(if d.fw.is_some() { "In this app" } else { "To install" }, d.bundled_text(), p));
        if let Some(r) = d.reset_text() {
            let v = if d.reset_problem {
                div().flex().items_center().gap(px(6.)).text_color(theme::red()).child(Icon::new(IconName::TriangleAlert).size(px(14.))).child(r)
            } else {
                div().child(r)
            };
            rows = rows.child(row("Last restart", v, p));
        }
        rows
    }

    fn known(&self, col: Div, d: &LocalDevice, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> Div {
        let name = d.name.clone().unwrap_or_default();
        let manual = d.update_path == UpdatePath::Manual;
        let can_update = d.can_write() && !manual;
        let recommended = d.update_recommended && can_update;
        let cmd = self.cmd.clone();
        let update = Button::new("update").label("Update firmware").disabled(!can_update).on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal));
        let update = if recommended { update.primary().large().min_w(px(180.)) } else { update.outline() };
        let cmd = self.cmd.clone();
        let identify = Button::new("local-identify")
            .outline()
            .when(recommended, |b| b.large())
            .label("Identify")
            .tooltip("Blink the receiver's light")
            .on_click(move |_, _, _| cmd.send(UiCommand::IdentifyLocal));
        let view = cx.entity().downgrade();
        let n2 = name.clone();
        let rename = Button::new("rename").outline().xsmall().label("Rename…").on_click(move |_, window, cx| {
            let n = n2.clone();
            let _ = view.update(cx, |v, cx| v.open_rename(n, window, cx));
        });
        let cmd = self.cmd.clone();
        let layout = self.layout_menu("local-layout", d.layout.unwrap_or_default(), move |l, _| cmd.send(UiCommand::SetLocalLayout(l)));
        let view = cx.entity().downgrade();
        let (n3, l3) = (name.clone(), d.layout.unwrap_or_default());
        let replace = Button::new("replace-key").danger().outline().small().label("Replace key…").disabled(!can_update).on_click(move |_, window, cx| {
            let n = n3.clone();
            let _ = view.update(cx, |v, cx| v.confirm_replace(n, l3, window, cx));
        });
        let view = cx.entity().downgrade();
        let n4 = name.clone();
        let forget = Button::new("forget").danger().outline().small().label("Forget…").on_click(move |_, window, cx| {
            let n = n4.clone();
            let _ = view.update(cx, |v, cx| v.confirm_forget(n, UiCommand::ForgetLocal, window, cx));
        });
        let settings = d.dev_id().map(|id| TargetSettings::stored(&self.cmd, id, d.os_override, d.swap, s.platform));
        let name_row = div().flex().items_center().gap(px(6.)).child(div().truncate().min_w_0().child(name.clone())).child(rename);
        col.when(manual, |c| c.child(callout(local::BUTTON_TITLE, local::BUTTON_THEN_UPDATE, p)))
            .child(div().flex().flex_wrap().items_center().gap(px(10.)).child(update).child(identify))
            .child(self.fw_rows(d, p))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(section("Settings", p))
                    .child(row("Name", name_row, p))
                    .child(row("Target keyboard", div().flex().child(layout), p))
                    .when_some(settings, |c, t| c.children(t.rows(p, |l, v| row(l, v, p).mt(px(6.))))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .mt(px(6.))
                    .pt(px(18.))
                    .border_t_1()
                    .border_color(p.hairline)
                    .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(format!(
                        "Replace key gives it a new key; other computers paired with it stop working. Forget deletes its key from {}.",
                        copy::host(s.platform)
                    )))
                    .child(div().flex().flex_wrap().items_center().gap(px(8.)).child(replace).child(forget)),
            )
    }

    /// "Replace the key?" with the warning, then SetUpLocal.
    pub(super) fn confirm_replace(&mut self, name: String, layout: Layout, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let (n, l) = (name.clone(), layout);
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Give this receiver a new key?"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().child(local::REPLACE_KEY_WARNING))
                        .child(div().text_color(p.muted).child(format!("It will be called “{name}” and type with the {} layout.", layout.name()))),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("replace-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("replace-go").primary().label("Replace key").on_click(move |_, window, cx| {
                            c.send(UiCommand::SetUpLocal { name: n.clone(), layout: l });
                            window.close_dialog(cx);
                        })),
                )
        });
    }

    /// "Forget “name”?", then `forget` ([`UiCommand::ForgetLocal`] for the
    /// receiver plugged in here, [`UiCommand::ForgetReceiver`] for a saved
    /// one). A deleted key can't be brought back, hence the question.
    pub(super) fn confirm_forget(&mut self, name: String, forget: UiCommand, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let forget = forget.clone();
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Forget “{name}”?")))
                .child(div().child("This computer deletes its key and can't control it any more. To use it again, set it up again."))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("forget-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("forget-go").danger().label("Forget").on_click(move |_, window, cx| {
                            c.send(forget.clone());
                            window.close_dialog(cx);
                        })),
                )
        });
    }

    /// Every receiver saved on this computer, each with its Forget button:
    /// the way to clear out the ones that are gone without selecting each
    /// first. Opened from Settings ("Manage…"), on top of it.
    pub(super) fn open_receivers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            // Rebuilt from the live state on every frame: a forgotten
            // receiver's row goes at once.
            let body = v.update(cx, |this, cx| this.saved_receivers(&p, cx));
            let body = body.unwrap_or_else(|| div().text_color(p.muted).child("No receiver is saved on this computer.").into_any_element());
            let room = (window.viewport_size().height - px(super::settings::SHEET_CHROME)).max(px(120.));
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Receivers saved on this computer"))
                .child(div().id("receivers-scroll").max_h(room).overflow_y_scroll().child(body))
                .footer(div().flex().justify_end().child(Button::new("receivers-done").primary().label("Done").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }

    /// The rows of [`Self::open_receivers`]. `None`: nothing is saved.
    fn saved_receivers(&mut self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.state.clone();
        if s.receivers.is_empty() {
            return None;
        }
        // A setup or update holds on to keys until it is done.
        let busy = s.local_job.as_ref().is_some_and(|j| j.running());
        let view = cx.entity().downgrade();
        let mut col = div().flex().flex_col().gap(px(8.)).pr(px(4.)).pb(px(4.));
        for (i, r) in s.receivers.iter().enumerate() {
            let status = match r {
                r if r.selected && s.link_up => "Connected",
                r if r.in_range => "In range",
                r if r.selected => "Selected",
                _ => "",
            };
            let (v, id, name) = (view.clone(), r.dev_id, r.name.clone());
            let forget = Button::new(("receiver-forget", i))
                .outline()
                .small()
                .label("Forget…")
                .accessibility_label(format!("Forget {name}"))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let n = name.clone();
                    let _ = v.update(cx, |this, cx| this.confirm_forget(n, UiCommand::ForgetReceiver(id), window, cx));
                });
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_h(px(32.))
                    .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                    .child(div().flex_none().text_size(px(size::SMALL)).text_color(p.muted).child(status))
                    .child(forget),
            );
        }
        if busy {
            col = col.child(div().text_size(px(size::SMALL)).text_color(p.muted).child("Wait until the receiver setup or update is done."));
        }
        Some(col.into_any_element())
    }

    fn open_rename(&mut self, current: String, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let i = input.clone();
            dialog
                .w(px(380.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Rename receiver"))
                .child(Input::new(&input).aria_label("New name"))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("rename-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("rename-go").primary().label("Rename").on_click(move |_, window, cx| {
                            c.send(UiCommand::RenameLocal(i.read(cx).value().to_string()));
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

pub fn layout_label(l: Layout) -> &'static str {
    match l {
        Layout::EnUs => "English (US)",
        Layout::EnGb => "English (UK), Windows / Linux",
        Layout::EnGbMac => "English (UK), Mac",
    }
}
