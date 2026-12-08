//! Help: the few things to know to use HIDCast, in one sheet. Opened by the
//! "?" in the header, or F1.
//!
//! Four short parts, in the order a new user meets them: setting up a
//! receiver, taking and returning control, the tools and keys for the other
//! computer, and what the receiver's light says. The shortcut shown is the one in use
//! now (it can be changed in Settings), and the keys are named as the other
//! computer's system names them.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;

use super::app::HidcastView;
use super::theme::{self, Palette, size};
use super::widgets::{self, CapOn, CapSize, Control as _, keycap, keycaps};
use crate::controller::{UiState, copy};

/// The width of the first column of a part: the name of an action or a
/// tool, the colour of the light.
const NAME_W: f32 = 104.;

impl HidcastView {
    /// Open the help sheet.
    pub(super) fn open_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let body = help_body(&v.read(cx).state, &p);
            // Scroll inside the sheet when it is taller than the window, as
            // the settings do.
            let room = (window.viewport_size().height - px(super::settings::SHEET_CHROME)).max(px(120.));
            let body = div().id("help-scroll").max_h(room).overflow_y_scroll().child(body);
            dialog
                .w(px(460.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Help"))
                .child(body)
                .footer(div().flex().justify_end().child(Button::new("help-done").ctl().primary().label("Done").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }
}

fn help_body(s: &UiState, p: &Palette) -> Div {
    // A part of the help: a well in the sheet with a small title, as the
    // parts of the settings.
    let part = |title: &str| widgets::well(p).flex().flex_col().gap(px(8.)).px(px(14.)).pt(px(12.)).pb(px(12.)).child(widgets::part_title(title.to_string(), p));
    let note = |text: String| div().text_size(px(size::SMALL)).text_color(p.muted).child(text);
    let name = |text: &str| div().flex_none().w(px(NAME_W)).font_weight(FontWeight::MEDIUM).child(text.to_string());

    // The shortcut in use, as keycaps.
    let mut hotkey = s.hotkey_caps.keys.clone();
    if hotkey.is_empty() {
        hotkey = vec![s.hotkey_short.clone()];
    }
    let shortcut = || keycaps(&hotkey, CapSize::Small, CapOn::Surface, p);
    let host = copy::host(s.platform);

    // --- Set up a receiver.
    let step = |n: usize, text: String| {
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(div().flex_none().w(px(12.)).text_color(p.muted).font_features(theme::tabular()).child(format!("{n}")))
            .child(div().flex_1().min_w_0().child(text))
    };
    let setup = part("Set up a receiver")
        .child(step(1, format!("Plug the receiver (the HIDCast USB dongle) into {host}. HIDCast offers to set it up.")))
        .child(step(2, "Move it to the computer you want to control. Nothing is installed there: HIDCast reaches the receiver over Bluetooth.".into()));

    // --- Take and return control.
    let keys_row = |what: &str, keys: Div| div().flex().items_center().min_h(px(26.)).child(name(what)).child(keys);
    let mut back = format!("The {} button in the window does the same. In control, your keyboard and mouse work on the other computer only.", copy::TAKE_CONTROL);
    if s.prefs.both_shifts {
        back.push_str(" Holding both Shift keys for half a second also returns control.");
    }
    let control = part("Take and return control")
        .child(keys_row(copy::TAKE_CONTROL, shortcut()))
        .child(keys_row(
            copy::RETURN_CONTROL,
            div().flex().items_center().gap(px(6.)).child(shortcut()).child(div().text_color(p.muted).child("then")).child(keycap("Esc", CapSize::Small, CapOn::Surface, p)),
        ))
        .child(note(back));

    // --- The other computer's keys, and the tools in the window.
    let tool = |what: &str, does: &str| div().flex().items_start().child(name(what)).child(div().flex_1().min_w_0().child(does.to_string()));
    let after: Vec<Div> = copy::command_line(s)
        .into_iter()
        .filter(|(k, _)| k != "Esc")
        .map(|(k, what)| div().flex().flex_none().items_center().gap(px(6.)).child(keycap(k, CapSize::Small, CapOn::Surface, p)).child(div().whitespace_nowrap().child(what)))
        .collect();
    let send = part("Keys and text for the other computer")
        // In the window's own order.
        .child(tool("Type text", "The clipboard, a file or a few lines"))
        .child(tool("Send keys", "Combinations such as Ctrl+Alt+Del"))
        .child(tool("Macros", "Key sequences you save"))
        .child(widgets::hairline(p).my(px(2.)))
        .child(note("From the keyboard, while in control: the shortcut, then".into()))
        .child(div().flex().flex_wrap().items_center().gap_x(px(14.)).gap_y(px(6.)).children(after));

    // --- The receiver's light. The colour is named too: it is not told by
    // the dot alone.
    let lamp = |color: Hsla, colour: &str, means: &str| {
        div()
            .flex()
            .items_center()
            .child(div().flex().flex_none().items_center().gap(px(8.)).w(px(NAME_W)).child(widgets::dot(color, 9.)).child(div().font_weight(FontWeight::MEDIUM).child(colour.to_string())))
            .child(div().flex_1().min_w_0().child(means.to_string()))
    };
    let light = part("The receiver's light").child(
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(lamp(theme::red(), "Red", "Not set up yet"))
            .child(lamp(theme::amber(), "Amber", "Set up, waiting for HIDCast"))
            .child(lamp(theme::green(), "Green", "Connected to HIDCast"))
            .child(lamp(theme::control(), "Blue", "HIDCast is in control")),
    );

    div().flex().flex_col().gap(px(10.)).child(setup).child(control).child(send).child(light)
}
