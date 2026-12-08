//! "Type text": the section under the hero (the clipboard, a file, a
//! snippet; a dropped file too), the preview dialog with its options, and
//! the progress bar with Stop while it types.
//!
//! The section has a fixed height in every state, so "Send keys" below it
//! never moves.

use std::path::Path;

use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, Icon, IconName, WindowExt as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::base::Selectable as _;
use gpui_kit::*;

use super::app::{HidcastView, mono_font};
use super::theme::{self, Palette, size};
use super::widgets::{self, Control as _};
use crate::controller::typing::{self, Size, Speed, TypeOptions};
use crate::controller::{UiCommand, UiState, copy};

/// The section's height below its heading (px).
/// Height of the Type text row (buttons, or progress while typing).
pub const ROW_H: f32 = 32.;
/// Lines and characters shown in the preview.
const PREVIEW_LINES: usize = 12;
const PREVIEW_CHARS: usize = 900;
/// Files larger than this aren't read (more than the typing limit anyway).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// "Wait after each line" choices (ms).
const LINE_WAITS: [u32; 5] = [0, 100, 250, 500, 1000];

/// Where the text came from (the dialog's first line).
#[derive(Clone)]
pub enum Source {
    Clipboard,
    File(String),
    Snippet,
}

impl Source {
    fn text(&self) -> String {
        match self {
            Source::Clipboard => "From the clipboard".into(),
            Source::File(n) => format!("From the file “{n}”"),
            Source::Snippet => "From the text you entered".into(),
        }
    }
}

fn wait_label(ms: u32) -> String {
    match ms {
        0 => "Off".into(),
        1000 => "1 s".into(),
        n => format!("{n} ms"),
    }
}

impl HidcastView {
    pub(super) fn snippet_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        if self.snippet.is_none() {
            self.snippet = Some(cx.new(|cx| TextareaState::new(window, cx).placeholder("Type or paste a few lines here…")));
        }
        self.snippet.clone().expect("set")
    }

    /// One compact row under the hero: the three ways to type text, or the
    /// progress with Stop while typing. Fixed height, so nothing below moves.
    pub(super) fn type_text(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let row = match &s.typing {
            Some(t) => self.typing_progress(t, p),
            None => self.type_sources(s, p, window, cx),
        };
        div().flex().flex_col().px(px(super::app::hero::PAD)).py(px(10.)).child(div().h(px(ROW_H)).flex_none().flex().items_center().gap(px(10.)).child(row))
    }

    fn type_sources(&mut self, s: &UiState, p: &Palette, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        // Also off while the target can't take anything (asleep, not there).
        let blocked = copy::send_blocked(s).filter(|_| s.link_up);
        let on = s.link_up && s.macro_progress.is_none() && blocked.is_none();
        let why = (!on).then_some(match blocked {
            Some(why) => why,
            None if s.link_up => "Wait for the macro to finish.",
            None => "Not connected to the receiver yet.",
        });
        let tip = format!("Typed as keystrokes with the {} layout. You can also drop a text file on the window.", s.layout.name());
        let view = cx.entity().downgrade();
        let clip = Button::new("type-clipboard")
            .outline()
            .ctl()
            .icon(Icon::new(IconName::Copy))
            .label("Clipboard")
            .disabled(!on)
            .tooltip(why.map(str::to_string).unwrap_or_else(|| tip.clone()))
            .on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    let t = cx.read_from_clipboard().and_then(|i| i.text()).unwrap_or_default();
                    this.open_type_preview(t, Source::Clipboard, window, cx);
                });
            });
        let view = cx.entity().downgrade();
        let file = Button::new("type-file")
            .outline()
            .ctl()
            .icon(Icon::new(IconName::File))
            .label("File…")
            .disabled(!on)
            .tooltip(why.map(str::to_string).unwrap_or_else(|| tip.clone()))
            .on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.pick_file(window, cx));
            });
        let view = cx.entity().downgrade();
        let text = Button::new("type-snippet")
            .outline()
            .ctl()
            .label("Text…")
            .disabled(!on)
            .tooltip(why.map(str::to_string).unwrap_or(tip))
            .on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.open_snippet_dialog(window, cx));
            });
        div()
            .flex()
            .flex_1()
            .items_center()
            .gap(px(super::app::TOOL_GAP))
            .child(widgets::tool_label("Type text", p))
            .child(clip)
            .child(file)
            .child(text)
    }

    /// "Text…": a box to type or paste into, then the usual preview.
    fn open_snippet_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.snippet_field(window, cx);
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, _, _| {
            let f = field.clone();
            let v = view.clone();
            dialog
                .w(px(480.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Type text"))
                .child(
                    Textarea::new(&field)
                        .h(px(160.))
                        .border_color(p.cap_edge)
                        .text_size(px(size::SMALL))
                        .aria_label("Text to type"),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("snippet-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("snippet-next").ctl().primary().label("Next").on_click(move |_, window, cx| {
                            let t = f.read(cx).value().to_string();
                            window.close_dialog(cx);
                            let _ = v.update(cx, |this, cx| this.open_type_preview(t, Source::Snippet, window, cx));
                        })),
                )
        });
    }

    fn typing_progress(&self, t: &typing::TypingProgress, p: &Palette) -> Div {
        let cmd = self.cmd.clone();
        let f = t.fraction();
        let left = typing::duration_text(t.time_left());
        div()
            .flex()
            .flex_1()
            .items_center()
            .gap(px(12.))
            .child(widgets::tool_label("Typing…", p).mr(px(super::app::TOOL_GAP - 12.)))
            .child(div().flex_1().h(px(6.)).rounded_full().bg(p.hairline).child(div().h_full().rounded_full().bg(p.text).w(relative(f))))
            .child(
                div()
                    .text_size(px(size::SMALL))
                    .text_color(p.muted)
                    .font_features(theme::tabular())
                    .child(format!("{} / {} · {left} left", typing::group(t.done), typing::group(t.total))),
            )
            .child(
                Button::new("type-stop")
                    .danger()
                    .ctl()
                    .label("Stop")
                    .tooltip("Stop typing now and let go of every key")
                    .on_click(move |_, _, _| cmd.send(UiCommand::CancelMacro)),
            )
    }

    fn pick_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Type".into()) });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| this.type_file(&path, window, cx));
            }
        })
        .detach();
    }

    /// Read a text file (picked or dropped) and show the preview.
    pub(super) fn type_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string());
        let text = match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => Err(format!("“{name}” is a folder. Choose a text file.")),
            Ok(m) if m.len() > MAX_FILE_BYTES => Err(format!(
                "“{name}” is too large to type ({} MB). HIDCast types at most {} characters at a time.",
                m.len() / (1024 * 1024),
                typing::group(typing::MAX_CHARS)
            )),
            Ok(_) => match std::fs::read(path) {
                Ok(b) => String::from_utf8(b).map_err(|_| format!("“{name}” isn't plain text (UTF-8), so HIDCast can't type it.")),
                Err(e) => Err(format!("Can't open “{name}”: {e}")),
            },
            Err(e) => Err(format!("Can't open “{name}”: {e}")),
        };
        match text {
            Ok(t) => self.open_type_preview(t, Source::File(name), window, cx),
            Err(e) => self.state.last_error = Some(e),
        }
        cx.notify();
    }

    /// The preview: the first lines (unsupported characters highlighted),
    /// counts, layout, time, options; then Type (or Skip them and type).
    pub(super) fn open_type_preview(&mut self, text: String, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        self.type_opts = self.state.type_options;
        let view = cx.entity().downgrade();
        let p = Palette::get(cx);
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(v) = view.upgrade() else { return dialog };
            let (s, opts) = {
                let v = v.read(cx);
                (v.state.clone(), v.type_opts)
            };
            let layout = s.layout;
            let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "the other computer".into());
            let check = typing::check(&text, layout, &opts);
            let empty = text.is_empty();
            let skip = !check.unsupported.is_empty();
            let too_long = check.size == Size::TooLong;
            let ok = s.link_up && !empty && !too_long && s.typing.is_none() && s.macro_progress.is_none() && check.chars > check.unsupported.len();
            let stats = format!(
                "{} characters · {} line{} · {} layout · {}",
                typing::group(check.chars),
                typing::group(check.lines),
                if check.lines == 1 { "" } else { "s" },
                layout.name(),
                typing::duration_text(check.estimate)
            );
            let note = |icon: IconName, color: Hsla, t: String| {
                div().flex().items_start().gap(px(8.)).child(div().pt(px(1.)).child(Icon::new(icon).size(px(15.)).text_color(color))).child(div().flex_1().min_w_0().child(t))
            };
            let mut body = div().flex().flex_col().gap(px(10.)).child(div().text_color(p.muted).child(source.text()));
            if empty {
                body = body.child(note(
                    IconName::CircleAlert,
                    theme::red(),
                    match source {
                        Source::Clipboard => "The clipboard has no text. Copy some text, then try again.".into(),
                        _ => "There is no text to type.".into(),
                    },
                ));
            } else {
                body = body.child(preview(&text, &check.unsupported, &p)).child(div().text_color(p.muted).font_features(theme::tabular()).child(stats));
            }
            if too_long {
                body = body.child(note(
                    IconName::CircleAlert,
                    theme::red(),
                    format!(
                        "This is too long to type in one go: HIDCast types at most {} characters. Split it into smaller parts.",
                        typing::group(typing::MAX_CHARS)
                    ),
                ));
            } else if check.size == Size::Long {
                body = body.child(note(
                    IconName::Info,
                    p.muted,
                    format!("This is long. Typing it takes {}. You can stop at any time.", typing::duration_text(check.estimate)),
                ));
            }
            if skip && !too_long {
                let n = check.unsupported.len();
                body = body.child(note(
                    IconName::TriangleAlert,
                    theme::red(),
                    format!(
                        "The {} layout can't type {} ({n} character{}, highlighted). Skip them, or cancel and choose the right keyboard layout in Settings.",
                        layout.name(),
                        typing::char_list(&check.unsupported_chars),
                        if n == 1 { "" } else { "s" }
                    ),
                ));
            }
            if !s.link_up {
                body = body.child(note(IconName::Info, p.muted, "Not connected to the receiver yet.".into()));
            }
            body = body.child(widgets::hairline(&p)).child(options(view.clone(), opts, &p));

            let cmd = s.target_dev_id.map(|id| (id, v.read(cx).cmd.clone()));
            let t = text.clone();
            let label = if skip { "Skip them and type".to_string() } else { format!("Type on {target}") };
            dialog
                .w(px(480.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Type text on {target}")))
                .child(body)
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("type-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("type-go").ctl().primary().label(label).disabled(!ok).on_click(move |_, window, cx| {
                            if let Some((_, c)) = &cmd {
                                c.send(UiCommand::TypeText { text: t.clone(), options: opts, skip_unsupported: skip });
                            }
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

/// The first lines of `text`, with the characters at `bad` (char
/// positions) highlighted.
fn preview(text: &str, bad: &[usize], p: &Palette) -> impl IntoElement {
    let mut shown = String::new();
    let mut ranges = Vec::new();
    let mut lines = 0;
    let mut cut = false;
    for (i, c) in text.chars().enumerate() {
        if i >= PREVIEW_CHARS || lines >= PREVIEW_LINES {
            cut = true;
            break;
        }
        let start = shown.len();
        match c {
            '\n' => {
                lines += 1;
                shown.push_str("⏎\n");
            }
            '\r' => {}
            '\t' => shown.push_str("⇥ "),
            c => shown.push(c),
        }
        if bad.binary_search(&i).is_ok() {
            ranges.push(start..shown.len());
        }
    }
    if cut {
        shown.push_str("\n…");
    } else if shown.ends_with('\n') {
        // The mark of the last line break is shown; an empty line after
        // it would only make a short text scroll.
        shown.pop();
    }
    let style = HighlightStyle { background_color: Some(theme::red().opacity(0.28)), font_weight: Some(FontWeight::BOLD), ..Default::default() };
    // The box stays; the text scrolls in it, with a pill at its edge.
    let text = div()
        .max_h(px(170.))
        .overflow_y_scrollbar()
        .id("type-preview")
        .p(px(12.))
        .font_family(mono_font())
        .text_size(px(size::SMALL))
        .child(StyledText::new(shown).with_highlights(ranges.into_iter().map(move |r| (r, style))));
    div().rounded(px(8.)).bg(p.surface).border_1().border_color(p.hairline).overflow_hidden().child(text)
}

/// Change the options and save them for this receiver.
fn apply(view: &WeakEntity<HidcastView>, cx: &mut App, f: impl FnOnce(&mut TypeOptions)) {
    let _ = view.update(cx, |this, cx| {
        let mut n = this.type_opts;
        f(&mut n);
        this.type_opts = n;
        if let Some(id) = this.state.target_dev_id {
            this.cmd.send(UiCommand::SetTypeOptions { dev_id: id, options: n });
        }
        cx.notify();
    });
}

/// Speed, line endings, the wait after each line. A change is saved for
/// this receiver.
fn options(view: WeakEntity<HidcastView>, o: TypeOptions, p: &Palette) -> Div {
    let row = |label: &'static str, control: AnyElement| {
        div().flex().items_center().justify_between().gap(px(12.)).child(div().text_color(p.text).child(label)).child(control)
    };
    let v = view.clone();
    let speed = ButtonGroup::new("type-speed")
        .outline()
        .children(Speed::ALL.iter().enumerate().map(|(i, s)| {
            Button::new(("speed", i)).ctl_seg().label(format!("{} · {} ms", s.label(), s.key_delay().as_millis())).selected(o.speed == *s)
        }))
        .on_click(move |ix: &Vec<usize>, _, cx| {
            if let Some(&i) = ix.first() {
                apply(&v, cx, |n| n.speed = Speed::ALL[i]);
            }
        });
    let v = view.clone();
    let lines = ButtonGroup::new("type-lines")
        .outline()
        .child(Button::new("lines-enter").ctl_seg().label("Enter after each").selected(!o.skip_blank_lines))
        .child(Button::new("lines-skip").ctl_seg().label("Skip blank lines").selected(o.skip_blank_lines))
        .on_click(move |ix: &Vec<usize>, _, cx| {
            if let Some(&i) = ix.first() {
                apply(&v, cx, |n| n.skip_blank_lines = i == 1);
            }
        });
    let v = view;
    let wait = ButtonGroup::new("type-wait")
        .outline()
        .children(LINE_WAITS.iter().enumerate().map(|(i, ms)| Button::new(("wait", i)).ctl_seg().label(wait_label(*ms)).selected(o.line_wait_ms == *ms)))
        .on_click(move |ix: &Vec<usize>, _, cx| {
            if let Some(&i) = ix.first() {
                apply(&v, cx, |n| n.line_wait_ms = LINE_WAITS[i]);
            }
        });
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(row("Speed", speed.into_any_element()))
        .child(row("Lines", lines.into_any_element()))
        .child(row("Wait after each line", wait.into_any_element()))
}
