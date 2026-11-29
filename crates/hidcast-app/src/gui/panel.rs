//! The receiver panel: a HIDCast dongle plugged into THIS computer. Set up a
//! new one, update or manage a known one, re-key one from another computer,
//! and show a setup / update in progress. Calm styling, no amber.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hidcast_link::Layout;

use super::app::HidcastView;
use super::theme::{self, Palette, size};
use super::widgets;
use crate::controller::local::{self, LocalDevice, LocalJobView, LocalKind, UpdatePath};
use crate::controller::{UiCommand, UiState, copy};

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
        .child(div().flex_1().text_color(p.text).child(text.into()))
}

impl HidcastView {
    /// The section, or nothing when no dongle is plugged in here and no job
    /// result is showing.
    pub(super) fn receiver_panel(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if s.local_job.is_none() && s.local_device.is_none() {
            return None;
        }
        let title = format!("Plugged into {}", copy::host(s.platform));
        let body: AnyElement = match (&s.local_job, &s.local_device) {
            (Some(j), _) => self.job(j, p).into_any_element(),
            (None, Some(d)) => self.device(d, s, p, window, cx).into_any_element(),
            (None, None) => return None,
        };
        Some(
            div()
                .flex()
                .flex_col()
                .py(px(20.))
                .child(widgets::heading(title, p))
                .child(div().mt(px(12.)).child(body))
                .into_any_element(),
        )
    }

    fn job(&self, j: &LocalJobView, p: &Palette) -> Div {
        let cmd = self.cmd.clone();
        let mut col = div().flex().flex_col().gap(px(10.)).child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(j.title.clone()));
        match &j.outcome {
            None => {
                col = col.child(div().text_color(p.muted).child(j.step.clone()));
                let f = j.percent.map(|p| p as f32 / 100.);
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div().flex_1().h(px(6.)).rounded_full().bg(p.hairline).child(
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
                )
                .child(div().text_size(px(size::SMALL)).text_color(p.muted).child("Keep it plugged in until this finishes."));
            }
            Some(Ok(m)) => {
                col = col.child(note(IconName::CircleCheck, theme::green(), m.clone(), p)).child(
                    div().flex().child(Button::new("job-ok").outline().small().label("OK").on_click(move |_, _, _| cmd.send(UiCommand::DismissLocalJob))),
                );
            }
            Some(Err(e)) => {
                col = col.child(note(IconName::CircleAlert, theme::red(), e.clone(), p)).child(
                    div().flex().child(Button::new("job-ok").outline().small().label("OK").on_click(move |_, _, _| cmd.send(UiCommand::DismissLocalJob))),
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

    fn layout_menu(&self, id: &'static str, current: Layout, on_pick: impl Fn(Layout, &mut App) + 'static) -> impl IntoElement {
        let pick = std::rc::Rc::new(on_pick);
        Button::new(id).outline().small().dropdown_caret(true).label(current.name()).dropdown_menu(move |mut menu, _, _| {
            for l in LAYOUTS {
                let pk = pick.clone();
                menu = menu.item(PopupMenuItem::new(layout_label(l)).checked(l == current).on_click(move |_, _, cx| pk(l, cx)));
            }
            menu
        })
    }

    /// Name + layout fields and the setup button.
    fn setup_form(&mut self, d: &LocalDevice, button: &'static str, warn: bool, enabled: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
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
        let go = Button::new("setup-go").primary().label(button).disabled(!enabled).on_click(move |_, window, cx| {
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
            .child(div().flex().mt(px(4.)).child(go))
    }

    fn device(&mut self, d: &LocalDevice, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap(px(10.));
        let no_fw = d.bundled.is_none();
        let fw_missing = || note(IconName::Info, p.muted, "This build of HIDCast has no bundled firmware for this board, so it can't set it up or update it.", p);
        match &d.kind {
            LocalKind::New(kind) => {
                col = col
                    .child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Set up this dongle"))
                    .child(div().text_color(p.muted).child(d.summary.clone()))
                    .when(no_fw, |c| c.child(fw_missing()))
                    .child(self.setup_form(d, "Set up receiver", false, d.can_write(), window, cx));
                if *kind == local::BootloaderKind::Uf2 && d.can_write() {
                    let cmd = self.cmd.clone();
                    col = col.child(
                        div().flex().items_center().gap(px(8.)).ml(px(-8.)).child(
                            Button::new("update-only")
                                .ghost()
                                .small()
                                .label("Update firmware only (keep its key)")
                                .on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal)),
                        ),
                    );
                }
            }
            LocalKind::Known => col = self.known(col, d, s, p, cx),
            LocalKind::UnknownKey | LocalKind::NoKey => {
                let other = d.kind == LocalKind::UnknownKey;
                let manual = d.update_path == UpdatePath::Manual;
                col = col
                    .child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(if other { "Set up on another computer" } else { "Not set up yet" }))
                    .child(div().text_color(p.muted).child(if other {
                        format!("{} This computer doesn't have its key, so it can't control it. Set it up again here to give it a new key.", d.summary)
                    } else {
                        format!("{} Set it up to give it a key.", d.summary)
                    }))
                    .child(self.fw_rows(d, p))
                    .when(no_fw, |c| c.child(fw_missing()))
                    .when(manual, |c| c.child(note(IconName::Info, p.muted, local::MANUAL_BOOTLOADER, p)))
                    .child(self.setup_form(d, if other { "Set up again on this computer" } else { "Set up receiver" }, other, d.can_write() && !manual, window, cx));
            }
            LocalKind::UnsupportedBoard | LocalKind::Unreadable(_) => {
                col = col.child(note(IconName::Info, p.muted, d.summary.clone(), p));
            }
        }
        if d.others > 0 {
            col = col.child(div().text_size(px(size::SMALL)).text_color(p.muted).child(format!(
                "{} more plugged in. Unplug the others to manage them one at a time.",
                d.others
            )));
        }
        col
    }

    fn fw_rows(&self, d: &LocalDevice, p: &Palette) -> Div {
        let mut rows = div().flex().flex_col().gap(px(4.));
        if let Some(fw) = d.fw_text() {
            rows = rows.child(row("Firmware", fw, p));
        }
        rows = rows.child(row("Bundled with app", d.bundled_text(), p));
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
        let cmd = self.cmd.clone();
        let update = Button::new("update").label("Update firmware").disabled(!can_update).on_click(move |_, _, _| cmd.send(UiCommand::UpdateLocal));
        let update = if d.update_recommended { update.primary() } else { update.outline() }.small();
        let cmd = self.cmd.clone();
        let identify = Button::new("local-identify").outline().small().label("Identify").on_click(move |_, _, _| cmd.send(UiCommand::IdentifyLocal));
        let view = cx.entity().downgrade();
        let n2 = name.clone();
        let rename = Button::new("rename").outline().small().label("Rename…").on_click(move |_, window, cx| {
            let n = n2.clone();
            let _ = view.update(cx, |v, cx| v.open_rename(n, window, cx));
        });
        let cmd = self.cmd.clone();
        let layout = self.layout_menu("local-layout", d.layout.unwrap_or_default(), move |l, _| cmd.send(UiCommand::SetLocalLayout(l)));
        let view = cx.entity().downgrade();
        let (n3, l3) = (name.clone(), d.layout.unwrap_or_default());
        let replace = Button::new("replace-key").ghost().small().label("Replace key…").disabled(!can_update).on_click(move |_, window, cx| {
            let n = n3.clone();
            let _ = view.update(cx, |v, cx| v.confirm_replace(n, l3, window, cx));
        });
        let view = cx.entity().downgrade();
        let n4 = name.clone();
        let forget = Button::new("forget").ghost().small().label("Forget…").on_click(move |_, window, cx| {
            let n = n4.clone();
            let _ = view.update(cx, |v, cx| v.confirm_forget(n, window, cx));
        });
        let status = if d.is_target {
            format!("{} It is the receiver selected above.", d.summary)
        } else {
            d.summary.clone()
        };
        let _ = s;
        col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).truncate().child(copy::target_label(&name))),
        )
        .child(div().text_color(p.muted).child(status))
        .child(self.fw_rows(d, p).child(row("Target keyboard", div().flex().child(layout), p)))
        .when(d.update_recommended && can_update, |c| {
            c.child(note(IconName::Info, p.muted, format!("The app bundles firmware {}. Update to use it.", d.bundled_text()), p))
        })
        .when(manual, |c| c.child(note(IconName::Info, p.muted, local::MANUAL_BOOTLOADER, p)))
        .child(div().flex().flex_wrap().items_center().gap(px(8.)).mt(px(4.)).child(update).child(identify).child(rename))
        .child(div().flex().flex_wrap().items_center().gap(px(4.)).ml(px(-8.)).child(replace).child(forget))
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

    fn confirm_forget(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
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
                            c.send(UiCommand::ForgetLocal);
                            window.close_dialog(cx);
                        })),
                )
        });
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
