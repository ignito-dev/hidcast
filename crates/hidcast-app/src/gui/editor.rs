//! The macro editor: the list (add, edit, delete, reorder) and one macro's
//! page (name, command key, target computers, ask first, steps). Drafts and
//! their checks are UI-agnostic ([`crate::controller::editing`]); this file
//! only draws them and keeps the text fields in step.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::app::{HidcastView, mono_font};
use super::theme::{self, Palette, size};
use super::widgets::{self, CapOn, CapSize, Control as _, keycap};
use crate::controller::editing::{self, MacroDraft, Mods, OS_CHOICES, StepDraft, StepKind};
use crate::controller::typing;
use crate::controller::{TargetOs, UiCommand, UiState, copy, target};

/// The open editor.
pub struct MacroEditor {
    pub drafts: Vec<MacroDraft>,
    /// The macro whose page is open; `None` = the list.
    pub open: Option<usize>,
    name: Option<Entity<InputState>>,
    /// Per step of the open macro: its text field (Type, Wait, or a key
    /// combination typed as text).
    fields: Vec<Option<Entity<InputState>>>,
    /// The step whose key combination is being recorded.
    capturing: Option<usize>,
    capture_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl HidcastView {
    pub(super) fn open_macro_editor(&mut self, open: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.cmd.send(UiCommand::ReloadMacros);
        let drafts: Vec<MacroDraft> = self.state.macro_library.iter().map(MacroDraft::from_macro).collect();
        self.editor = Some(MacroEditor { drafts, open: None, name: None, fields: Vec::new(), capturing: None, capture_focus: cx.focus_handle(), _subs: Vec::new() });
        if let Some(i) = open {
            self.edit_macro(i, window, cx);
        }
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let (body, problem, page) = v.update(cx, |this, cx| {
                let body = this.editor_body(&p, window, cx);
                let e = this.editor.as_ref();
                let problem = e.and_then(|e| editing::problems(&e.drafts).into_iter().next().map(|(_, t)| t));
                (body, problem, e.and_then(|e| e.open).is_some())
            });
            let (v1, v2) = (view.clone(), view.clone());
            let ok = problem.is_none();
            dialog
                .w(px(580.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(if page { "Edit macro" } else { "Macros" }))
                .child(body)
                .on_close(move |_, _, cx| {
                    let _ = v1.update(cx, |this, _| this.editor = None);
                })
                .footer(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().text_size(px(size::SMALL)).text_color(theme::red()).line_clamp(2).children(problem))
                        .child(Button::new("ed-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("ed-save").ctl().primary().label("Save").disabled(!ok).on_click(move |_, window, cx| {
                            let saved = v2.update(cx, |this, _| {
                                let set = this.editor.as_ref().map(|e| editing::to_set(&e.drafts));
                                match set {
                                    Some(Ok(set)) => {
                                        this.cmd.send(UiCommand::SaveMacros(set));
                                        true
                                    }
                                    _ => false,
                                }
                            });
                            if saved.unwrap_or(false) {
                                window.close_dialog(cx);
                            }
                        })),
                )
        });
    }

    /// Open macro `i`'s page: fresh text fields for its name and steps.
    fn edit_macro(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.editor.as_mut() else { return };
        if i >= e.drafts.len() {
            return;
        }
        e.open = Some(i);
        e.capturing = None;
        self.rebuild_fields(window, cx);
    }

    fn rebuild_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.editor.as_mut() else { return };
        let Some(i) = e.open else { return };
        let d = e.drafts[i].clone();
        let mut subs = Vec::new();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(d.name.clone()));
        subs.push(cx.subscribe(&name, move |this: &mut HidcastView, inp, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let t = inp.read(cx).value().to_string();
                if let Some(d) = this.editor.as_mut().and_then(|e| e.drafts.get_mut(i)) {
                    d.name = t;
                }
                cx.notify();
            }
        }));
        let mut fields = Vec::new();
        for (j, st) in d.steps.iter().enumerate() {
            let text_field = matches!(st.kind, StepKind::Type | StepKind::Wait | StepKind::Press | StepKind::Release)
                || (st.kind == StepKind::Keys && !st.text.is_empty() && editing::normalise_chord(&st.text).is_err());
            if !text_field {
                fields.push(None);
                continue;
            }
            let f = cx.new(|cx| InputState::new(window, cx).default_value(st.text.clone()));
            subs.push(cx.subscribe(&f, move |this: &mut HidcastView, inp, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let t = inp.read(cx).value().to_string();
                    if let Some(s) = this.editor.as_mut().and_then(|e| e.drafts.get_mut(i)).and_then(|d| d.steps.get_mut(j)) {
                        s.text = t;
                    }
                    cx.notify();
                }
            }));
            fields.push(Some(f));
        }
        let e = self.editor.as_mut().expect("editor");
        e.name = Some(name);
        e.fields = fields;
        e._subs = subs;
    }

    /// Change the open macro's draft (and its fields when steps move).
    fn with_draft(&mut self, rebuild: bool, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut MacroDraft)) {
        if let Some(e) = self.editor.as_mut()
            && let Some(i) = e.open
            && let Some(d) = e.drafts.get_mut(i)
        {
            f(d);
        }
        if rebuild {
            self.rebuild_fields(window, cx);
        }
        cx.notify();
    }

    fn editor_body(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = self.editor.as_ref() else { return div().into_any_element() };
        let inner = match e.open {
            None => self.macro_list(p, cx).into_any_element(),
            Some(i) => self.macro_page(i, p, window, cx).into_any_element(),
        };
        div().id("editor-scroll").max_h(px(470.)).overflow_y_scroll().pr(px(4.)).child(inner).into_any_element()
    }

    fn macro_list(&mut self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let e = self.editor.as_ref().expect("editor");
        let n = e.drafts.len();
        let mut col = div().flex().flex_col();
        if let Some(err) = &self.state.macro_library_error {
            col = col.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .mb(px(10.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(15.)).text_color(theme::red()))
                    .child(div().flex_1().text_size(px(size::SMALL)).child(format!("Your macros file couldn't be read ({err}). Saving here replaces it."))),
            );
        }
        if n == 0 {
            col = col.child(div().py(px(16.)).text_color(p.muted).child("No macros yet. Add one to send a sequence of keys with one click."));
        }
        for (i, d) in e.drafts.iter().enumerate() {
            let clash = editing::slot_clash(&e.drafts, i).map(|j| e.drafts[j].name.clone());
            let view = cx.entity().downgrade();
            let act = move |f: fn(&mut HidcastView, usize, &mut Window, &mut Context<HidcastView>)| {
                let v = view.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let _ = v.update(cx, |this, cx| f(this, i, window, cx));
                }
            };
            col = col.when(i > 0, |c| c.child(div().h(px(1.)).bg(p.hairline))).child(
                div()
                    .id(("ed-row", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .min_h(px(48.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(if d.name.trim().is_empty() { "(no name)".to_string() } else { d.name.clone() }))
                            .child(div().truncate().text_size(px(size::SMALL)).text_color(p.muted).child(d.subtitle())),
                    )
                    .when_some(clash, |r, other| {
                        r.child(
                            div()
                                .id(("ed-clash", i))
                                .child(Icon::new(IconName::TriangleAlert).size(px(15.)).text_color(theme::red()))
                                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(format!("Same key as “{other}”")).build(window, cx)),
                        )
                    })
                    .child(keycap(d.slot.map(|s| s.to_string()).unwrap_or_else(|| "–".into()), CapSize::Small, CapOn::Surface, p))
                    .child(Button::new(("ed-up", i)).ghost().ctl_icon().icon(Icon::new(IconName::ChevronUp)).accessibility_label("Move up").disabled(i == 0).on_click(act(|t, i, _, cx| {
                        if let Some(e) = t.editor.as_mut() {
                            e.drafts.swap(i - 1, i);
                        }
                        cx.notify();
                    })))
                    .child(Button::new(("ed-down", i)).ghost().ctl_icon().icon(Icon::new(IconName::ChevronDown)).accessibility_label("Move down").disabled(i + 1 == n).on_click(act(|t, i, _, cx| {
                        if let Some(e) = t.editor.as_mut() {
                            e.drafts.swap(i, i + 1);
                        }
                        cx.notify();
                    })))
                    .child(Button::new(("ed-edit", i)).outline().ctl().label("Edit").on_click(act(|t, i, w, cx| t.edit_macro(i, w, cx))))
                    .child(Button::new(("ed-del", i)).ghost().ctl_icon().icon(Icon::new(IconName::Delete)).accessibility_label("Delete macro").on_click(act(|t, i, _, cx| {
                        if let Some(e) = t.editor.as_mut() {
                            e.drafts.remove(i);
                        }
                        cx.notify();
                    }))),
            );
        }
        let view = cx.entity().downgrade();
        col.child(div().flex().mt(px(12.)).child(Button::new("ed-add").outline().ctl().icon(Icon::new(IconName::Plus)).label("Add macro").on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| {
                let Some(e) = this.editor.as_mut() else { return };
                let name = editing::new_name(&e.drafts);
                e.drafts.push(MacroDraft::new(name));
                let i = e.drafts.len() - 1;
                this.edit_macro(i, window, cx);
                cx.notify();
            });
        })))
    }

    fn macro_page(&mut self, i: usize, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let s = self.state.clone();
        let e = self.editor.as_ref().expect("editor");
        let d = e.drafts[i].clone();
        let clash = editing::slot_clash(&e.drafts, i).map(|j| e.drafts[j].name.clone());
        let name = e.name.clone();
        let fields = e.fields.clone();
        let capturing = e.capturing;
        let focus = e.capture_focus.clone();
        let label = |t: &'static str| div().w(px(130.)).flex_none().text_color(p.text).child(t);
        let line = |l: &'static str, right: AnyElement| div().flex().items_center().gap(px(12.)).min_h(px(32.)).child(label(l)).child(div().flex_1().min_w_0().child(right));

        let view = cx.entity().downgrade();
        let back = Button::new("ed-back").ghost().ctl_ghost().icon(Icon::new(IconName::ChevronLeft)).label("All macros").on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                if let Some(e) = this.editor.as_mut() {
                    e.open = None;
                    e.capturing = None;
                }
                cx.notify();
            });
        });

        // Command key.
        let view = cx.entity().downgrade();
        let slot = d.slot;
        let slot_menu = Button::new("ed-slot")
            .outline()
            .ctl()
            .dropdown_caret(true)
            .label(slot.map(|s| format!("Key {s}")).unwrap_or_else(|| "None".into()))
            .dropdown_menu(move |mut menu, _, _| {
                for v in std::iter::once(None).chain((1..=9).map(Some)) {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(v.map(|s: u8| format!("Key {s}")).unwrap_or_else(|| "None".into())).checked(slot == v).on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| this.with_draft(false, window, cx, |d| d.slot = v));
                        }),
                    );
                }
                menu
            });
        let compact = s.hotkey_caps.compact();
        let slot_row = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(slot_menu.into_any_element())
            .child(div().text_size(px(size::SMALL)).text_color(if clash.is_some() { theme::red() } else { p.muted }).child(match (&clash, slot) {
                (Some(o), Some(n)) => format!("“{o}” also uses key {n} on the same computers."),
                (_, Some(n)) => format!("While in control: {compact}, then {n}."),
                _ => "Run it from this window only.".to_string(),
            }));

        // Target computers.
        let view = cx.entity().downgrade();
        let any = Checkbox::new("ed-os-any").label("Any").checked(d.os.is_empty()).on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| this.with_draft(false, window, cx, |d| d.set_any_os()));
        });
        let mut os_row = div().flex().flex_wrap().gap(px(14.)).child(any);
        for (k, o) in OS_CHOICES.iter().enumerate() {
            let view = cx.entity().downgrade();
            let o = *o;
            os_row = os_row.child(Checkbox::new(("ed-os", k)).label(os_label(o)).checked(d.os.contains(&o)).on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.with_draft(false, window, cx, |d| d.toggle_os(o)));
            }));
        }
        let view = cx.entity().downgrade();
        let confirm = Switch::new("ed-confirm").checked(d.confirm).accessibility_label("Ask before running").on_click(move |on, window, cx| {
            let on = *on;
            let _ = view.update(cx, |this, cx| this.with_draft(false, window, cx, |d| d.confirm = on));
        });

        // Steps.
        let mut steps = div().flex().flex_col().gap(px(8.));
        let n = d.steps.len();
        for (j, st) in d.steps.iter().enumerate() {
            let field = fields.get(j).cloned().flatten();
            steps = steps.child(self.step_row(j, n, st, field, capturing == Some(j), &focus, &s, p, window, cx));
        }
        let mut add = div().flex().flex_wrap().gap(px(8.)).mt(px(4.));
        for k in StepKind::OFFERED {
            let view = cx.entity().downgrade();
            add = add.child(Button::new(SharedString::from(format!("ed-add-{}", k.label()))).ghost().ctl_ghost().icon(Icon::new(IconName::Plus)).label(k.label()).on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.with_draft(true, window, cx, |d| d.steps.push(StepDraft::new(k)));
                    if k == StepKind::Keys
                        && let Some(e) = this.editor.as_mut()
                        && let Some(i) = e.open
                    {
                        e.capturing = Some(e.drafts[i].steps.len() - 1);
                        e.capture_focus.focus(window, cx);
                    }
                });
            }));
        }

        // Test run.
        let m = d.to_macro();
        let can_test = s.link_up && m.is_ok() && s.macro_progress.is_none() && s.typing.is_none();
        let view = cx.entity().downgrade();
        let test = Button::new("ed-test")
            .outline()
            .ctl()
            .icon(Icon::new(IconName::Play))
            .label("Test run…")
            .disabled(!can_test)
            .tooltip(if !s.link_up { "Connect to a receiver first" } else { "Run it on the other computer now, before saving" })
            .on_click(move |_, window, cx| {
                if let Ok(m) = m.clone() {
                    let _ = view.update(cx, |this, cx| this.confirm_test(m, window, cx));
                }
            });

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().flex().ml(px(-8.)).child(back))
            .child(line("Name", name.map(|n| Input::new(&n).aria_label("Macro name").into_any_element()).unwrap_or_else(|| div().into_any_element())))
            .child(line("Command key", slot_row.into_any_element()))
            .child(line("Run on", os_row.into_any_element()))
            .child(line("Ask before running", div().flex().child(confirm).into_any_element()))
            .child(widgets::hairline(p))
            .child(div().flex().items_center().child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Steps")).child(test))
            .child(steps)
            .child(add)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_row(
        &self,
        j: usize,
        n: usize,
        st: &StepDraft,
        field: Option<Entity<InputState>>,
        capturing: bool,
        focus: &FocusHandle,
        s: &UiState,
        p: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let view = cx.entity().downgrade();
        let kind = st.kind;
        let kind_menu = Button::new(("ed-kind", j)).ghost().ctl_ghost().dropdown_caret(true).label(kind.label()).dropdown_menu(move |mut menu, _, _| {
            for k in StepKind::OFFERED {
                let v = view.clone();
                menu = menu.item(PopupMenuItem::new(k.label()).checked(k == kind).on_click(move |_, window, cx| {
                    let _ = v.update(cx, |this, cx| {
                        this.with_draft(true, window, cx, |d| {
                            if let Some(s) = d.steps.get_mut(j)
                                && s.kind != k
                            {
                                *s = StepDraft::new(k);
                            }
                        })
                    });
                }));
            }
            menu
        });
        let err = st.to_step().err().filter(|_| !st.text.trim().is_empty());
        let content: AnyElement = match (kind, field) {
            (_, Some(f)) => {
                let mut c = div().flex().flex_col().gap(px(4.)).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().flex_1().child(Input::new(&f).aria_label(kind.label())))
                        .when(kind == StepKind::Wait, |d| d.child(div().text_color(p.muted).child("ms"))),
                );
                if kind == StepKind::Type {
                    let check = typing::check(&st.text, s.layout, &Default::default());
                    if !check.unsupported.is_empty() {
                        c = c.child(unsupported_line(&st.text, &check.unsupported, &check.unsupported_chars, s, p));
                    }
                }
                c.into_any_element()
            }
            (StepKind::Keys, None) => {
                let view = cx.entity().downgrade();
                let v2 = cx.entity().downgrade();
                let shown = if capturing {
                    "Press the keys now…".to_string()
                } else if st.text.is_empty() {
                    "Click, then press the keys".to_string()
                } else {
                    st.text.clone()
                };
                let focused = capturing && focus.is_focused(window);
                let fcs = focus.clone();
                let capture = div()
                    .id(("ed-capture", j))
                    .when(capturing, |d| d.track_focus(focus))
                    .flex_1()
                    .h(px(28.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if focused { theme::control() } else { p.cap_edge })
                    .bg(p.surface)
                    .font_family(mono_font())
                    .text_size(px(size::SMALL))
                    .text_color(if st.text.is_empty() || capturing { p.muted } else { p.text })
                    .cursor_pointer()
                    .child(shown)
                    .on_click(move |_, window, cx| {
                        fcs.focus(window, cx);
                        let _ = view.update(cx, |this, cx| {
                            if let Some(e) = this.editor.as_mut() {
                                e.capturing = Some(j);
                            }
                            cx.notify();
                        });
                    })
                    .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                        if !capturing {
                            return;
                        }
                        cx.stop_propagation();
                        let ks = &ev.keystroke;
                        let m = Mods { ctrl: ks.modifiers.control, alt: ks.modifiers.alt, shift: ks.modifiers.shift, platform: ks.modifiers.platform };
                        let host = crate::controller::KeyPlatform::current();
                        if let Some(chord) = editing::chord_from_ui(m, &ks.key, host) {
                            let _ = v2.update(cx, |this, cx| {
                                if let Some(e) = this.editor.as_mut() {
                                    e.capturing = None;
                                }
                                this.with_draft(false, window, cx, |d| {
                                    if let Some(s) = d.steps.get_mut(j) {
                                        s.text = chord;
                                    }
                                });
                            });
                        }
                    });
                let view = cx.entity().downgrade();
                let as_text = Button::new(("ed-astext", j)).ghost().ctl_ghost().label("Type it").tooltip("Type the combination as text, such as Ctrl+Alt+Del").on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let Some(e) = this.editor.as_mut() else { return };
                        e.capturing = None;
                        let Some(i) = e.open else { return };
                        let f = cx.new(|cx| InputState::new(window, cx).placeholder("Ctrl+Alt+Del"));
                        let sub = cx.subscribe(&f, move |this: &mut HidcastView, inp, ev: &InputEvent, cx| {
                            if matches!(ev, InputEvent::Change) {
                                let t = inp.read(cx).value().to_string();
                                if let Some(s) = this.editor.as_mut().and_then(|e| e.drafts.get_mut(i)).and_then(|d| d.steps.get_mut(j)) {
                                    s.text = t;
                                }
                                cx.notify();
                            }
                        });
                        let e = this.editor.as_mut().expect("editor");
                        if let Some(slot) = e.fields.get_mut(j) {
                            *slot = Some(f);
                        }
                        e._subs.push(sub);
                        cx.notify();
                    });
                });
                div().flex().items_center().gap(px(6.)).child(capture).child(as_text).into_any_element()
            }
            _ => div().into_any_element(),
        };
        let view = cx.entity().downgrade();
        let act = move |f: fn(&mut MacroDraft, usize)| {
            let v = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = v.update(cx, |this, cx| this.with_draft(true, window, cx, |d| f(d, j)));
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.hairline)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().w(px(18.)).text_color(p.muted).font_features(theme::tabular()).child(format!("{}", j + 1)))
                    .child(kind_menu)
                    .child(div().flex_1())
                    .child(Button::new(("st-up", j)).ghost().ctl_icon().icon(Icon::new(IconName::ChevronUp)).accessibility_label("Move step up").disabled(j == 0).on_click(act(|d, j| d.steps.swap(j - 1, j))))
                    .child(Button::new(("st-down", j)).ghost().ctl_icon().icon(Icon::new(IconName::ChevronDown)).accessibility_label("Move step down").disabled(j + 1 == n).on_click(act(|d, j| d.steps.swap(j, j + 1))))
                    .child(Button::new(("st-del", j)).ghost().ctl_icon().icon(Icon::new(IconName::Delete)).accessibility_label("Delete step").on_click(act(|d, j| {
                        d.steps.remove(j);
                    }))),
            )
            .child(div().pl(px(24.)).child(content))
            .when_some(err, |d, e| d.child(div().pl(px(24.)).text_size(px(size::SMALL)).text_color(theme::red()).child(e)))
    }

    /// "Run “Login” on the HIDCast receiver now?" (the editor's Test run).
    fn confirm_test(&mut self, m: crate::controller::Macro, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.state;
        let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "the other computer".into());
        let steps = hidcast_macros::describe(&m);
        let problem = hidcast_macros::validate(&m, s.layout).err().map(|e| e.to_string());
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let mm = m.clone();
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Test “{}” on {target}?", m.name)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().text_color(p.muted).child("It sends these steps now, in order, without saving:"))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .p(px(12.))
                                .rounded(px(8.))
                                .bg(p.surface)
                                .border_1()
                                .border_color(p.hairline)
                                .font_family(mono_font())
                                .text_size(px(size::SMALL))
                                .children(steps.iter().map(|st| div().child(st.clone()))),
                        )
                        .when_some(problem.clone(), |d, e| d.child(div().text_color(theme::red()).child(e))),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("test-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("test-run").ctl().primary().label("Run now").disabled(problem.is_some()).on_click(move |_, window, cx| {
                            c.send(UiCommand::TestMacro(mm.clone()));
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

fn os_label(o: TargetOs) -> &'static str {
    match o {
        TargetOs::MacOs => "Mac",
        TargetOs::Bios => "BIOS",
        o => target::os_name(o),
    }
}

/// "The en-US layout can't type: caf[é]" with the characters highlighted.
fn unsupported_line(text: &str, bad: &[usize], chars: &[char], s: &UiState, p: &Palette) -> Div {
    let mut shown = String::new();
    let mut ranges = Vec::new();
    for (i, c) in text.chars().take(120).enumerate() {
        let start = shown.len();
        match c {
            '\n' => shown.push('⏎'),
            '\t' => shown.push('⇥'),
            c => shown.push(c),
        }
        if bad.binary_search(&i).is_ok() {
            ranges.push(start..shown.len());
        }
    }
    let style = HighlightStyle { background_color: Some(theme::red().opacity(0.28)), font_weight: Some(FontWeight::BOLD), ..Default::default() };
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .text_size(px(size::SMALL))
        .child(div().text_color(theme::red()).child(format!(
            "The {} layout on {} can't type {}.",
            s.layout.name(),
            s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "this receiver".into()),
            typing::char_list(chars)
        )))
        .child(div().font_family(mono_font()).text_color(p.muted).child(StyledText::new(shown).with_highlights(ranges.into_iter().map(move |r| (r, style)))))
}
