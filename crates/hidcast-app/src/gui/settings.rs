//! The settings sheet: the hotkey (presets or a recorded shortcut), sounds,
//! opening at login, the selected receiver's keyboard and target computer,
//! then everything about keys in one section (the saved
//! receivers, where keys are kept, a backup of them), the key history, the
//! log folder.
//!
//! The sheet's content is rebuilt from the view's live state on every
//! frame, so a change (from here or the controller) shows at once.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::app::{HidcastView, Mode, target_settings};
use super::theme::{self, Palette, size};
use super::widgets::{self, CapOn, CapSize, Control as _, keycaps};
use crate::controller::editing::{self, HOTKEY_PRESETS, Mods};
use crate::controller::{KeyBackend, Password, UiCommand, UiState, copy};
use hidcast_capture::HotkeyConfig;

/// The sheet's height outside its scrolling body: window margins, padding,
/// title and footer (px).
pub(super) const SHEET_CHROME: f32 = 176.;

/// Recording a new hotkey.
#[derive(Clone)]
pub struct HotkeyRec {
    pub focus: FocusHandle,
    /// Why the last combination was refused.
    pub error: Option<String>,
}

impl HidcastView {
    /// Open the settings sheet.
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let body = v.update(cx, |this, cx| this.settings_body(&p, window, cx));
            // Scroll inside the sheet when it is taller than the window: the
            // body gets what is left after the title, footer and margins.
            let room = (window.viewport_size().height - px(SHEET_CHROME)).max(px(120.));
            let body = div().id("settings-scroll").max_h(room).overflow_y_scroll().child(body);
            let v2 = view.clone();
            dialog
                .w(px(460.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
                .child(body)
                .on_close(move |_, _, cx| {
                    let _ = v2.update(cx, |this, cx| this.stop_recording(cx));
                })
                .footer(div().flex().justify_end().child(Button::new("settings-done").ctl().primary().label("Done").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }

    pub(super) fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.hotkey_rec = Some(HotkeyRec { focus, error: None });
        self.cmd.send(UiCommand::RecordingHotkey(true));
        cx.notify();
    }

    pub(super) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.hotkey_rec.take().is_some() {
            self.cmd.send(UiCommand::RecordingHotkey(false));
            cx.notify();
        }
    }

    /// A key press while recording: use it if it's a safe shortcut.
    fn recorded(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let m = Mods { ctrl: ks.modifiers.control, alt: ks.modifiers.alt, shift: ks.modifiers.shift, platform: ks.modifiers.platform };
        if ks.key == "escape" && m == Mods::default() {
            self.stop_recording(cx);
            return;
        }
        let Some(chord) = editing::chord_from_ui(m, &ks.key, self.state.platform) else { return };
        match editing::parse_hotkey(&chord) {
            Ok(h) => {
                self.set_hotkey(h.to_string());
                self.stop_recording(cx);
            }
            Err(e) => {
                if let Some(r) = self.hotkey_rec.as_mut() {
                    r.error = Some(e);
                }
                cx.notify();
            }
        }
    }

    /// Apply a hotkey (the controller checks it again).
    fn set_hotkey(&mut self, text: String) {
        if self.mode != Mode::Live {
            // Canned states: show it, nothing to send it to.
            if let Ok(h) = HotkeyConfig::parse(&text) {
                let p = self.state.platform;
                self.state.prefs.hotkey = h.to_string();
                self.state.hotkey_caps = copy::hotkey_caps(&h, p);
                self.state.hotkey_text = crate::controller::banner::hotkey_text(&h, p);
                self.state.hotkey_short = crate::controller::banner::hotkey_short(&h, p);
            }
        }
        self.cmd.send(UiCommand::SetHotkey(text));
    }

    fn settings_body(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let s = self.state.clone();
        let pp = *p;
        let row = |label: &str, right: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .min_h(px(32.))
                .child(div().text_color(pp.text).child(label.to_string()))
                .child(right)
        };
        // A part of the settings: a well in the sheet, with a small title
        // and its rows (as the groups of the receiver view).
        let section = |title: &str| {
            widgets::well(&pp).flex().flex_col().gap(px(8.)).px(px(14.)).pt(px(12.)).pb(px(10.)).child(widgets::part_title(title.to_string(), &pp))
        };
        let mut col = div().flex().flex_col().gap(px(10.));

        // --- Taking control.
        let part = section("Take or return control").child(self.hotkey_rows(&s, p, window, cx));
        let cmd = self.cmd.clone();
        let view = cx.entity().downgrade();
        col = col.child(part.child(row(
            "Holding both Shift keys returns control",
            Switch::new("both-shifts")
                .checked(s.prefs.both_shifts)
                .accessibility_label("Holding both Shift keys returns control")
                .on_click(move |on, _, cx| {
                    cmd.send(UiCommand::SetBothShifts(*on));
                    let _ = view.update(cx, |this, cx| {
                        this.state.prefs.both_shifts = *on;
                        cx.notify();
                    });
                })
                .into_any_element(),
        )));

        // --- This computer.
        let cmd = self.cmd.clone();
        let sounds = s.prefs.sounds;
        let view = cx.entity().downgrade();
        let mut part = section("This computer").child(row(
            "Sounds when control moves",
            Switch::new("sounds")
                .checked(sounds)
                .accessibility_label("Play sounds")
                .on_click(move |on, _, cx| {
                    cmd.send(UiCommand::SetSounds(*on));
                    let _ = view.update(cx, |this, cx| {
                        this.state.prefs.sounds = *on;
                        cx.notify();
                    });
                })
                .into_any_element(),
        ));
        if let Some(on) = s.prefs.launch_at_login {
            let cmd = self.cmd.clone();
            part = part.child(row(
                "Open HIDCast at login",
                Switch::new("login")
                    .checked(on)
                    .accessibility_label("Open HIDCast at login")
                    .on_click(move |on, _, _| cmd.send(UiCommand::SetLaunchAtLogin(*on)))
                    .into_any_element(),
            ));
        }
        col = col.child(part);

        // --- The selected receiver.
        if let (Some(id), Some(name)) = (s.target_dev_id, s.target.clone()) {
            let cmd = self.cmd.clone();
            let layout = self.layout_menu("settings-layout", s.layout, move |l, _| cmd.send(UiCommand::SetLayout { dev_id: id, layout: l }));
            let view = cx.entity().downgrade();
            let phone_name = name.clone();
            let pair = Button::new("pair-phone").outline().ctl().label("Pair a phone…").on_click(move |_, window, cx| {
                let n = phone_name.clone();
                let _ = view.update(cx, |this, cx| this.open_pair_phone(id, n, window, cx));
            });
            col = col.child(
                section(&format!("Receiver “{name}”"))
                    .child(row("Keyboard layout of the other computer", div().flex().child(layout).into_any_element()))
                    .child(target_settings(&self.cmd, id, &s).render(p))
                    .child(row("Use it from a phone too", pair.into_any_element())),
            );
        }

        // --- Receivers and keys: everything about the keys in one place.
        let mut part = section("Receivers and keys");
        // The saved receivers, to forget one: also one that isn't selected
        // or plugged in (the receiver panel's Forget needs it on USB), such
        // as one that is gone or an entry kept for an old key.
        let saved = s.receivers.len();
        if saved > 0 {
            let view = cx.entity().downgrade();
            let manage = Button::new("manage-receivers").outline().ctl().label("Manage…").on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.open_receivers(window, cx));
            });
            part = part.child(row(
                "Saved on this computer",
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(size::SMALL)).text_color(pp.muted).child(if saved == 1 { "1 receiver".to_string() } else { format!("{saved} receivers") }))
                    .child(manage)
                    .into_any_element(),
            ));
        }
        col = col.child(
            part.child(div().min_h(px(26.)).flex().items_center().child("Where keys are kept"))
                .child(self.key_store_rows(&s, p, cx))
                .child(self.backup_rows(&s, p, cx)),
        );

        // --- History and logs.
        let cmd = self.cmd.clone();
        let n = s.prefs.usage_entries;
        let view = cx.entity().downgrade();
        let history = Button::new("reset-usage").outline().ctl().label("Reset").disabled(n == 0).on_click(move |_, _, cx| {
            cmd.send(UiCommand::ResetUsage);
            let _ = view.update(cx, |this, cx| {
                this.state.prefs.usage_entries = 0;
                cx.notify();
            });
        });
        let logs = Button::new("open-logs").outline().ctl().label("Open log folder").on_click(|_, _, cx| {
            if let Some(d) = crate::desktop::log_dir() {
                let _ = std::fs::create_dir_all(&d);
                cx.open_with_system(&d);
            }
        });
        col.child(
            section("History and help")
                .child(row(
                    "Your most-used keys",
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(if n == 0 { "No history yet".to_string() } else { format!("{n} remembered") }))
                        .child(history)
                        .into_any_element(),
                ))
                .child(row("Logs, for reporting a problem", logs.into_any_element())),
        )
        .pr(px(4.))
            .pb(px(4.))
            .into_any_element()
    }

    /// The hotkey menu, its keycaps, and the recording box.
    fn hotkey_rows(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let plat = s.platform;
        let current = HotkeyConfig::parse(&s.prefs.hotkey).unwrap_or_default();
        let preset = editing::hotkey_preset(&current);
        let label = editing::hotkey_label(&current, plat);
        let view = cx.entity().downgrade();
        let menu = Button::new("hotkey-menu").outline().ctl().dropdown_caret(true).label(if preset.is_some() { label.clone() } else { format!("{label} (recorded)") }).dropdown_menu(
            move |mut menu, _, _| {
                for (i, ps) in HOTKEY_PRESETS.iter().enumerate() {
                    let h = HotkeyConfig::parse(ps).unwrap_or_default();
                    let v = view.clone();
                    let text = ps.to_string();
                    menu = menu.item(PopupMenuItem::new(editing::hotkey_label(&h, plat)).checked(preset == Some(i)).on_click(move |_, _, cx| {
                        let t = text.clone();
                        let _ = v.update(cx, |this, cx| {
                            this.stop_recording(cx);
                            this.set_hotkey(t);
                            cx.notify();
                        });
                    }));
                }
                let v = view.clone();
                menu.separator().item(PopupMenuItem::new("Record a shortcut…").on_click(move |_, window, cx| {
                    let _ = v.update(cx, |this, cx| this.start_recording(window, cx));
                }))
            },
        );
        let caps = keycaps(&s.hotkey_caps.keys, CapSize::Small, CapOn::Surface, p);
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().flex().items_center().justify_between().gap(px(12.)).child(menu).child(caps));
        if let Some(rec) = self.hotkey_rec.clone() {
            let view = cx.entity().downgrade();
            let focused = rec.focus.is_focused(window);
            col = col.child(
                div()
                    .id("hotkey-capture")
                    .track_focus(&rec.focus)
                    .capture_key_down(move |ev: &KeyDownEvent, _, cx| {
                        cx.stop_propagation();
                        let ks = ev.keystroke.clone();
                        let _ = view.update(cx, |this, cx| this.recorded(&ks, cx));
                    })
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(12.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if focused { p.accent } else { p.cap_edge })
                    .bg(p.raised)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Press the new shortcut now"))
                    .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(
                        "Hold Ctrl, Alt or ⌘/Win and press a key. Your keyboard stays on this computer while you do. Esc cancels.",
                    ))
                    .when_some(rec.error, |d, e| {
                        d.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(6.))
                                .mt(px(4.))
                                .child(Icon::new(IconName::CircleAlert).size(px(14.)).text_color(theme::red()))
                                .child(div().flex_1().min_w_0().text_size(px(size::SMALL)).child(e)),
                        )
                    }),
            );
        }
        col
    }

    fn key_store_rows(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> Div {
        let ks = s.key_store.clone();
        let view = cx.entity().downgrade();
        let opt = |id: &'static str, label: &'static str, k: KeyBackend| {
            let v = view.clone();
            Radio::new(id).label(label).checked(ks.backend == Some(k)).disabled(!ks.switchable || ks.busy).on_click(move |_, window, cx| {
                let _ = v.update(cx, |this, cx| this.confirm_key_store(k, window, cx));
            })
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(opt("ks-file", "Key file (no password prompts)", KeyBackend::File))
            .child(opt("ks-keychain", "System keychain", KeyBackend::Keychain))
            .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(if ks.busy { "Moving keys…".to_string() } else { ks.detail.clone() }))
    }
}

/// Label and field of a password dialog.
fn password_row(label: &'static str, input: &Entity<InputState>, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(div().w(px(110.)).flex_none().text_color(p.muted).child(label))
        .child(div().flex_1().min_w_0().child(Input::new(input).aria_label(label)))
}

impl HidcastView {
    /// "Backup of your keys": save every receiver to a password-protected
    /// file, or load one. Loading is offered with nothing saved too: that
    /// is the new computer.
    fn backup_rows(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> Div {
        let ks = &s.key_store;
        let off = ks.busy || ks.backup_busy;
        let view = cx.entity().downgrade();
        let save = Button::new("keys-save").outline().ctl().label("Save a backup…").disabled(off || s.receivers.is_empty()).on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| this.open_save_backup(window, cx));
        });
        let view = cx.entity().downgrade();
        let load = Button::new("keys-load").outline().ctl().label("Load a backup…").disabled(off).on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| this.pick_backup(window, cx));
        });
        let result = |icon: IconName, color: Hsla, text: String| {
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(div().pt(px(1.)).child(Icon::new(icon).size(px(15.)).text_color(color)))
                .child(div().flex_1().min_w_0().child(text))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .min_h(px(32.))
                    .child(div().child("Backup of your keys"))
                    .child(div().flex().gap(px(8.)).child(save).child(load)),
            )
            .when(ks.backup_busy, |d| d.child(div().text_size(px(size::SMALL)).text_color(p.muted).child("Working…")))
            .when_some(ks.backup_result.clone().filter(|_| !ks.backup_busy), |d, r| {
                d.child(match r {
                    Ok(m) => result(IconName::CircleCheck, theme::green(), m),
                    Err(e) => result(IconName::CircleAlert, theme::red(), e),
                })
            })
    }

    /// Ask for the backup's password (twice), then where to save it.
    pub(super) fn open_save_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let n = self.state.receivers.len();
        let first = cx.new(|cx| InputState::new(window, cx).masked(true));
        let again = cx.new(|cx| InputState::new(window, cx).masked(true));
        let problem: Rc<Cell<Option<&'static str>>> = Rc::default();
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (a, b, pr, v) = (first.clone(), again.clone(), problem.clone(), view.clone());
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Save a backup of your keys"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(div().child(copy::backup_holds(n)))
                        .child(div().text_color(p.muted).child(copy::BACKUP_WARNING))
                        .child(password_row("Password", &first, &p))
                        .child(password_row("Again", &again, &p))
                        .when_some(problem.get(), |d, e| d.child(div().text_color(theme::red()).child(e))),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("backup-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("backup-go").ctl().primary().label("Choose where to save…").on_click(move |_, window, cx| {
                            let (x, y) = (a.read(cx).value().to_string(), b.read(cx).value().to_string());
                            if let Some(e) = copy::backup_password_problem(&x, &y) {
                                pr.set(Some(e));
                                window.refresh();
                                return;
                            }
                            window.close_dialog(cx);
                            let _ = v.update(cx, |this, cx| this.save_backup(Password(x), window, cx));
                        })),
                )
        });
    }

    /// The save panel, then the backup itself.
    fn save_backup(&mut self, password: Password, window: &mut Window, cx: &mut Context<Self>) {
        let dir = directories::UserDirs::new()
            .map(|u| u.document_dir().unwrap_or(u.home_dir()).to_path_buf())
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("HIDCast keys.{}", hidcast_core::backup::EXTENSION)));
        let cmd = self.cmd.clone();
        cx.spawn_in(window, async move |_, _| {
            if let Ok(Ok(Some(mut path))) = rx.await {
                if path.extension().is_none() {
                    path.set_extension(hidcast_core::backup::EXTENSION);
                }
                cmd.send(UiCommand::ExportKeys { path, password });
            }
        })
        .detach();
    }

    /// Choose a backup file, then ask for its password.
    fn pick_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Load".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| this.open_load_backup(path, window, cx));
            }
        })
        .detach();
    }

    pub(super) fn open_load_backup(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let name = file_name(&path);
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (c, i, path) = (cmd.clone(), input.clone(), path.clone());
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Load a backup of keys"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(div().child(format!("From “{name}”.")))
                        .child(div().text_color(p.muted).child(copy::BACKUP_LOAD_WHAT))
                        .child(password_row("Password", &input, &p)),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("load-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("load-go").ctl().primary().label("Load keys").on_click(move |_, window, cx| {
                            c.send(UiCommand::ImportKeys { path: path.clone(), password: Password(i.read(cx).value().to_string()) });
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Settings opened from canned states start a recording at once
/// (`hotkey-record` shot).
pub fn demo_recording(v: &mut HidcastView, window: &mut Window, cx: &mut Context<HidcastView>, error: Option<&str>) {
    v.start_recording(window, cx);
    if let Some(r) = v.hotkey_rec.as_mut() {
        r.error = error.map(str::to_string);
    }
}
