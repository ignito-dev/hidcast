//! The "receiver on USB" view: a HIDCast dongle plugged into THIS computer
//! replaces the remote-control window. Set up a new one, update or manage a
//! known one, keep or replace the key of one from another computer, and
//! show a setup / update in progress. Calm styling: the only colour is the
//! cable's, which is the dongle's light (amber, or red with no key of ours).
//!
//! No captions: a line of text is here only when it names what is plugged
//! in, or says something to do. A control shows only when it applies.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, IconName, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hidcast_link::Layout;

use super::app::{BODY_TOP, HidcastView, MARGIN, TargetSettings, hero};
use super::route::{self, Route, RouteMode};
use super::theme::{self, Palette, Signal, size};
use super::widgets::{self, Control as _, ctl};
use crate::controller::local::{self, LocalDevice, LocalJobView, LocalKind, UpdatePath};
use crate::controller::{UiCommand, UiState, copy, usb_view};

pub const LAYOUTS: [Layout; 3] = [Layout::EnUs, Layout::EnGb, Layout::EnGbMac];

/// One label / value row.
fn row(label: &str, value: impl IntoElement, p: &Palette) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(12.))
        // The label stands on the middle of a control, and so does a value
        // that is one line of text.
        .child(div().flex().flex_none().items_center().w(px(132.)).h(px(ctl::H)).text_color(p.muted).child(label.to_string()))
        .child(div().flex().flex_col().justify_center().flex_1().min_w_0().min_h(px(ctl::H)).child(value))
}

/// A part of the receiver view: a group with a small title (as in the
/// settings), then its rows.
fn section(title: &str, p: &Palette) -> Div {
    form(p).gap(px(12.)).child(widgets::part_title(title.to_string(), p))
}

/// A group of the receiver view with something to fill in or to do.
fn form(p: &Palette) -> Div {
    widgets::group(p).px(px(hero::PAD)).py(px(14.))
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
        .rounded(px(theme::radius::GROUP))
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

impl HidcastView {
    /// The whole window body while a dongle is plugged into this computer:
    /// the picture (this computer, the cable, the dongle), a heading when
    /// there is something to say, then what can be done.
    pub(super) fn usb_view(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (t, reduced_motion) = self.motion();
        let cable = match usb_view::line(s) {
            usb_view::Line::Ready => route::Cable::Ready,
            usb_view::Line::NoKey => route::Cable::NoKey,
            usb_view::Line::Grey => route::Cable::Grey,
        };
        // The panel's colour is the cable's, which is the dongle's light.
        let signal = match cable {
            route::Cable::Ready => Signal::Standby,
            route::Cable::NoKey => Signal::Fault,
            route::Cable::Grey => Signal::Calm,
        };
        let r = Route { mode: RouteMode::Local, flow: 0., t, reduced_motion, link_ok: false, cable, signal };
        let picture = route::route(r, copy::host_title(s.platform), &usb_view::node(s), "", None, p);
        // As the main view's hero: the state's light (a tick, a warning
        // sign, or a light in the panel's colour) before the heading, then
        // its sentence.
        let heading = usb_view::heading(s).map(|hd| {
            let lamp: AnyElement = if hd.ok {
                Icon::new(IconName::CircleCheck).size(px(20.)).text_color(theme::green()).into_any_element()
            } else if hd.problem {
                Icon::new(IconName::TriangleAlert).size(px(20.)).text_color(theme::red()).into_any_element()
            } else {
                match p.signal(signal) {
                    Some(c) => widgets::light(c, true).into_any_element(),
                    None => widgets::light(p.cap_edge, false).into_any_element(),
                }
            };
            div()
                .flex()
                .flex_col()
                .gap(px(hero::DETAIL_GAP))
                .mt(px(hero::HEADING_GAP))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(9.))
                        .text_size(px(size::TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(hero::HEADING))
                        .child(div().flex().flex_none().items_center().justify_center().w(px(20.)).h(px(hero::HEADING)).child(lamp))
                        .child(div().flex_1().min_w_0().child(hd.title)),
                )
                .when_some(hd.sentence, |d, t| {
                    d.child(div().line_height(px(hero::DETAIL / 2.)).text_color(if hd.problem { theme::red() } else { p.muted }).child(t))
                })
        });
        let body: AnyElement = match (&s.local_job, &s.local_device) {
            // It went well: the heading says so for a moment, over the
            // receiver's usual view once it is back on USB. Nothing to
            // confirm.
            (Some(j), Some(d)) if j.succeeded() => self.device(d, s, p, window, cx).into_any_element(),
            (Some(j), None) if j.succeeded() => div().into_any_element(),
            (Some(j), _) => self.job(j, p).into_any_element(),
            (None, Some(d)) => self.device(d, s, p, window, cx).into_any_element(),
            (None, None) => div().into_any_element(),
        };
        // The same panel as the main view's hero, at the same place: the
        // picture, then the heading when there is something to say.
        let hero = widgets::panel(
            signal,
            p,
            div().flex().flex_col().p(px(hero::PAD)).child(div().id("usb-picture").flex_none().h(px(route::NODE_H)).child(picture)).children(heading),
        );
        div().flex().flex_col().gap(px(12.)).px(px(MARGIN)).pt(px(BODY_TOP)).pb(px(MARGIN)).child(hero).child(body)
    }

    fn job(&self, j: &LocalJobView, p: &Palette) -> Div {
        let cmd = self.cmd.clone();
        let mut col = form(p).gap(px(12.));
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
            // A success has no view of its own: see `usb_view`'s body.
            Some(Ok(_)) => {}
            // A failure in full (the heading only names it), until it is
            // dismissed.
            Some(Err(e)) => {
                col = col
                    .child(note(IconName::CircleAlert, theme::red(), e.clone(), p))
                    .child(div().flex().child(Button::new("job-ok").ctl().outline().label("OK").on_click(move |_, _, _| cmd.send(UiCommand::DismissLocalJob))));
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
        Button::new(id).outline().ctl().dropdown_caret(true).label(current.name()).dropdown_menu(move |mut menu, _, _| {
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
        let go = Button::new("setup-go").primary().ctl_main().min_w(px(180.)).label(button).disabled(!enabled).on_click(move |_, window, cx| {
            let name = inp.read(cx).value().to_string();
            if warn {
                let _ = view.update(cx, |v, cx| v.confirm_replace(name.clone(), layout, window, cx));
            } else {
                cmd.send(UiCommand::SetUpLocal { name, layout });
            }
        });
        form(p)
            .gap(px(10.))
            .child(row("Name", div().w(px(220.)).child(Input::new(&input).aria_label("Receiver name")), p))
            .child(row("Target keyboard", div().flex().child(pick), p))
            .child(div().flex().mt(px(10.)).child(go))
    }

    /// A receiver from another computer: name and layout, then the two
    /// things to do with it. Keeping its key is the main one. Each button
    /// says what it does; a new key asks before it does it.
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
        let keep = Button::new("adopt-go").primary().ctl_main().min_w(px(180.)).label(format!("Keep its key and use it on {host}")).disabled(!enabled).on_click(
            move |_, _, cx| {
                let name = inp.read(cx).value().to_string();
                cmd.send(UiCommand::AdoptLocal { name, layout });
            },
        );
        let (view, inp) = (cx.entity().downgrade(), input.clone());
        let again = Button::new("setup-again").ctl().outline().label("Set up again with a new key…").disabled(!enabled).on_click(move |_, window, cx| {
            let name = inp.read(cx).value().to_string();
            let _ = view.update(cx, |v, cx| v.confirm_replace(name, layout, window, cx));
        });
        form(p)
            .gap(px(10.))
            .child(row("Name", div().w(px(220.)).child(Input::new(&input).aria_label("Receiver name")), p))
            .child(row("Target keyboard", div().flex().child(pick), p))
            .child(div().flex().mt(px(10.)).child(keep))
            .child(div().flex().child(again))
    }

    /// One of this computer's receivers, in update mode: update it, or
    /// give it a new key.
    fn boot_known(&mut self, d: &LocalDevice, p: &Palette, cx: &mut Context<Self>) -> Div {
        let cmd = self.cmd.clone();
        let update = Button::new("update").primary().ctl_main().min_w(px(180.)).label("Update firmware").disabled(!d.can_write()).on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal));
        let view = cx.entity().downgrade();
        let (name, layout) = (d.name.clone().unwrap_or_default(), d.layout.unwrap_or_default());
        let replace = Button::new("replace-key").ctl().outline().label("Replace key…").disabled(!d.can_write()).on_click(move |_, window, cx| {
            let n = name.clone();
            let _ = view.update(cx, |v, cx| v.confirm_replace(n, layout, window, cx));
        });
        form(p).gap(px(10.)).child(div().flex().child(update)).child(div().flex().child(replace))
    }

    fn device(&mut self, d: &LocalDevice, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let host = copy::host(s.platform);
        let no_fw = d.bundled.is_none();
        let fw_missing = || {
            widgets::notice(Signal::Calm, p).child(note(
                IconName::Info,
                p.muted,
                "This version of HIDCast has no firmware for this board, so it can't set it up or update it.",
                p,
            ))
        };
        // Above everything that would write it.
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(d.bundled_is_dev(), |c| {
                c.child(widgets::notice(Signal::Fault, p).child(note(IconName::TriangleAlert, theme::red(), local::DEV_FIRMWARE_WARNING, p)))
            });
        match &d.kind {
            LocalKind::New(kind) => {
                col = col.when(no_fw, |c| c.child(fw_missing())).child(self.setup_form(d, "Set up receiver".into(), false, d.can_write(), window, cx));
                // Its key couldn't be read, so it may be a receiver already:
                // the way to keep that key stays open.
                if *kind == local::BootloaderKind::Uf2 && d.boot_key == local::BootKey::Unknown && d.can_write() {
                    let cmd = self.cmd.clone();
                    col = col.child(div().flex().child(
                        Button::new("update-only").outline().ctl().label("Update firmware only").on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal)),
                    ));
                }
            }
            LocalKind::Known => col = self.known(col, d, p, cx),
            LocalKind::BootKnown => {
                col = col.when(no_fw, |c| c.child(fw_missing())).child(self.boot_known(d, p, cx));
            }
            LocalKind::BootOther => {
                col = col.when(no_fw, |c| c.child(fw_missing())).child(self.adopt_form(d, host, window, cx));
            }
            LocalKind::UnknownKey | LocalKind::NoKey => {
                let other = d.kind == LocalKind::UnknownKey;
                let manual = d.update_path == UpdatePath::Manual;
                col = col.when(no_fw, |c| c.child(fw_missing()));
                // Nothing here works until the receiver is in update mode
                // (it then shows as `New` or `BootOther`): until then the
                // one thing to do stands alone.
                col = if manual {
                    col.child(callout(local::BUTTON_TITLE, if other { local::BUTTON_THEN_CHOOSE } else { local::BUTTON_THEN_SET_UP }, p))
                } else if other {
                    // It can be restarted in update mode from here
                    // (development firmware): the same two choices.
                    col.child(self.adopt_form(d, host, window, cx))
                } else {
                    col.child(self.setup_form(d, "Set up receiver".into(), false, d.can_write(), window, cx))
                };
            }
            // The heading says it.
            LocalKind::UnsupportedBoard | LocalKind::Unreadable(_) => {}
        }
        if let Some(c) = &d.conflict {
            // Why the buttons above are off, and what to do about it.
            col = col.child(widgets::notice(Signal::Fault, p).child(note(IconName::TriangleAlert, theme::red(), c.message(), p)));
        } else if d.others > 0 {
            col = col.child(div().text_size(px(size::SMALL)).text_color(p.muted).child(format!(
                "{} more plugged in. Unplug the others to manage them one at a time.",
                d.others
            )));
        }
        col
    }

    /// One of this computer's receivers, running: its settings, its
    /// firmware (up to date, or a button to update it), then what removes
    /// it. Its last restart is mentioned only when it was a fault.
    fn known(&self, col: Div, d: &LocalDevice, p: &Palette, cx: &mut Context<Self>) -> Div {
        let name = d.name.clone().unwrap_or_default();
        let can_update = d.can_write() && d.update_path != UpdatePath::Manual;
        let cmd = self.cmd.clone();
        let newer = d.bundled.as_ref().and_then(|b| b.version).map(|(a, b, c)| format!("{a}.{b}.{c}"));
        let status = if !d.update_recommended {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(Icon::new(IconName::CircleCheck).size(px(15.)).text_color(theme::green()))
                .child("Up to date")
                .into_any_element()
        } else if can_update {
            let label = newer.map(|v| format!("Update to {v}")).unwrap_or_else(|| "Update".into());
            Button::new("update").primary().ctl().label(label).on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal)).into_any_element()
        } else {
            div().text_color(p.muted).child(newer.map(|v| format!("{v} available")).unwrap_or_else(|| "Update available".into())).into_any_element()
        };
        let firmware = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(div().font_features(theme::tabular()).child(d.fw_text().unwrap_or_default()))
            .child(status);
        let fault = d.reset_problem.then(|| {
            // "Watchdog (firmware hung) — please report": the last part is said once, below.
            let what = d.reset_text().map(|r| format!(": {}", r.to_lowercase().replace(" — please report", ""))).unwrap_or_else(|| " was a fault".into());
            note(IconName::TriangleAlert, theme::red(), format!("Last restart{what}. Please report it."), p)
        });
        let view = cx.entity().downgrade();
        let n2 = name.clone();
        let rename = Button::new("rename").outline().ctl().label("Rename…").on_click(move |_, window, cx| {
            let n = n2.clone();
            let _ = view.update(cx, |v, cx| v.open_rename(n, window, cx));
        });
        let cmd = self.cmd.clone();
        let layout = self.layout_menu("local-layout", d.layout.unwrap_or_default(), move |l, _| cmd.send(UiCommand::SetLocalLayout(l)));
        let view = cx.entity().downgrade();
        let (n3, l3) = (name.clone(), d.layout.unwrap_or_default());
        let replace = Button::new("replace-key").danger().outline().ctl().label("Replace key…").disabled(!can_update).on_click(move |_, window, cx| {
            let n = n3.clone();
            let _ = view.update(cx, |v, cx| v.confirm_replace(n, l3, window, cx));
        });
        let view = cx.entity().downgrade();
        let n4 = name.clone();
        let forget = Button::new("forget").danger().outline().ctl().label("Forget…").on_click(move |_, window, cx| {
            let n = n4.clone();
            let _ = view.update(cx, |v, cx| v.confirm_forget(n, UiCommand::ForgetLocal, window, cx));
        });
        // The moment to add a phone: the receiver is at hand, and while it
        // is plugged in here it can say when the phone has connected.
        let pair = d.dev_id().map(|id| {
            let (view, n5) = (cx.entity().downgrade(), name.clone());
            let button = Button::new("pair-phone").outline().ctl().label("Pair a phone…").on_click(move |_, window, cx| {
                let n = n5.clone();
                let _ = view.update(cx, |v, cx| v.open_pair_phone(id, n, window, cx));
            });
            row("Phone", div().flex().child(button), p)
        });
        let settings = d.dev_id().map(|id| TargetSettings::stored(&self.cmd, id, d.os_override));
        let name_row = div().flex().items_center().gap(px(6.)).child(div().truncate().min_w_0().child(name.clone())).child(rename);
        col.gap(px(12.))
            .child(
                section("Receiver", p)
                    .child(row("Name", name_row, p))
                    .child(row("Target keyboard", div().flex().child(layout), p))
                    .when_some(settings, |c, t| c.child(t.row(|l, v| row(l, v, p))))
                    .children(pair),
            )
            .child(section("Firmware", p).child(row("Installed", firmware, p)).children(fault))
            .child(section("Key", p).child(div().flex().flex_wrap().items_center().gap(px(8.)).child(replace).child(forget)))
    }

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
                        .child(Button::new("replace-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("replace-go").ctl().primary().label("Replace key").on_click(move |_, window, cx| {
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
                        .child(Button::new("forget-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("forget-go").ctl().danger().label("Forget").on_click(move |_, window, cx| {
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
                .footer(div().flex().justify_end().child(Button::new("receivers-done").ctl().primary().label("Done").on_click(|_, window, cx| window.close_dialog(cx))))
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
                .ctl()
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
                        .child(Button::new("rename-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("rename-go").ctl().primary().label("Rename").on_click(move |_, window, cx| {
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
