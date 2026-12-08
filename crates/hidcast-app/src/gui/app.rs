//! The main window: header, the route hero, the primary action, send keys,
//! macros, type clipboard, footer; plus the permission and no-receiver
//! screens and the dialogs.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::assets;
use super::audio::{Audio, Cue};
use super::editor::MacroEditor;
use super::settings::HotkeyRec;
use super::typetext::Source;
use super::overlay;
use super::route::{self, Route, RouteMode};
use super::theme::{self, Palette, Signal, size};
use super::widgets::{self, CapOn, CapSize, Control as _, keycap, keycaps};
use crate::controller::macros::{SoftKeyEntry, soft_key_groups, soft_keys};
use crate::controller::typing::TypeOptions;
use crate::controller::target::OVERRIDE_CHOICES;
use crate::controller::{
    ControllerHandle, KeyBackend, KeyPlatform, MacroView, PermissionProblem, Phase, TargetOs, UiCommand, UiState, banner,
    copy,
    usb_view::{self, UiMode},
};
use gpui_kit::component::input::{InputState, TextareaState};
use hidcast_link::Layout;

const FLOW_MS: f32 = 380.;

/// The hero panel's fixed geometry (px). The sum, [`hero::H`], is the same
/// in every state: nothing below the hero moves when the state changes.
pub mod hero {
    use super::widgets::PANEL_EDGE;
    /// Between the panel's edge and what is in it.
    pub const PAD: f32 = 14.;
    pub const TOP: f32 = PAD;
    pub const ROUTE: f32 = super::route::NODE_H;
    pub const HEADING_GAP: f32 = 12.;
    pub const HEADING: f32 = 28.;
    pub const DETAIL_GAP: f32 = 4.;
    /// One sentence (two lines at most).
    pub const DETAIL: f32 = 40.;
    /// With the detail's free second line (the sentence is one line as a
    /// rule) the button has more space above it than below.
    pub const BUTTON_GAP: f32 = 4.;
    pub const BUTTON: f32 = 44.;
    pub const KEYS_GAP: f32 = PAD;
    /// The strip along the panel's bottom: the shortcut that does what the
    /// button does, in small, as the legend under a console's button.
    pub const KEYS: f32 = 36.;
    pub const H: f32 = 2. * PANEL_EDGE + TOP + ROUTE + HEADING_GAP + HEADING + DETAIL_GAP + DETAIL + BUTTON_GAP + BUTTON + KEYS_GAP + KEYS;
}
/// The window's side margin (px): the panels' distance from its edges.
pub const MARGIN: f32 = 12.;
/// The header's height (px).
pub const HEADER: f32 = 44.;

/// Sends commands to the controller (a no-op for canned states).
#[derive(Clone, Default)]
pub struct Cmd(Option<Rc<RefCell<Option<ControllerHandle>>>>);

impl Cmd {
    pub fn live(h: Rc<RefCell<Option<ControllerHandle>>>) -> Self {
        Cmd(Some(h))
    }
    pub fn send(&self, c: UiCommand) {
        if let Some(h) = &self.0
            && let Some(h) = h.borrow().as_ref()
        {
            h.send(c);
        }
    }
}

/// How the view runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Real controller.
    Live,
    /// Canned state on screen (`--gui-smoke-test`).
    Demo,
    /// Canned state rendered offscreen to PNG: no overlay window, no motion.
    Shot,
}

/// The control line's animation (0 = at this Mac, 1 = reaches the target).
struct Flow {
    from: f32,
    to: f32,
    at: Instant,
}

impl Flow {
    fn value(&self, reduced: bool) -> f32 {
        if reduced {
            return self.to;
        }
        let k = (self.at.elapsed().as_secs_f32() * 1000. / FLOW_MS).clamp(0., 1.);
        let e = 1. - (1. - k).powi(3); // ease-out
        self.from + (self.to - self.from) * e
    }
    fn running(&self) -> bool {
        self.from != self.to && self.at.elapsed().as_secs_f32() * 1000. < FLOW_MS
    }
}

pub struct HidcastView {
    pub(super) cmd: Cmd,
    /// Receiver panel: the name field, and the default it was filled with.
    pub(super) name_input: Option<Entity<InputState>>,
    pub(super) name_for: Option<String>,
    pub(super) setup_layout: Layout,
    pub(super) mode: Mode,
    pub state: UiState,
    audio: Option<Audio>,
    /// Settings: recording a new hotkey.
    pub(super) hotkey_rec: Option<HotkeyRec>,
    /// The open "Pair a phone" dialog, and a count of its openings.
    pub(super) pairing: Option<super::pairing::PairDialog>,
    pub(super) pair_token: u64,
    /// "Type text": the snippet field, and the options the preview edits.
    pub(super) snippet: Option<Entity<TextareaState>>,
    pub(super) type_opts: TypeOptions,
    /// The open macro editor.
    pub(super) editor: Option<MacroEditor>,
    prev_phase: Option<Phase>,
    title: String,
    more_keys: bool,
    flow: Flow,
    started: Instant,
    reduced_motion: bool,
    overlay: Option<WindowHandle<overlay::OverlayView>>,
    overlay_pending: bool,
    /// The width the overlay window was opened with.
    overlay_w: f32,
    /// What the pill's alerts compared the state with last.
    alert_view: Option<copy::AlertView>,
    /// The alert in the pill, and when it goes.
    alert: Option<(copy::PillAlert, Instant)>,
    /// The macro whose confirmation dialog is open.
    confirming: Option<String>,
    /// Open this dialog on the first frame (shots).
    pub demo_dialog: Option<&'static str>,
    /// The window root (so Tab works before anything has focus).
    focus: FocusHandle,
    /// The primary button.
    primary_focus: FocusHandle,
    /// Where the body is scrolled to (its pill reads it).
    body_scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl HidcastView {
    pub fn new(cmd: Cmd, state: UiState, mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        if mode != Mode::Shot {
            subs.push(cx.observe_window_appearance(window, |_, window, cx| {
                theme::apply(is_dark(window.appearance()), cx);
            }));
        }
        let captured = banner::is_captured(&state.phase);
        let f = if captured { 1. } else { 0. };
        HidcastView {
            cmd,
            name_input: None,
            name_for: None,
            setup_layout: Layout::default(),
            mode,
            audio: if mode == Mode::Live { Some(Audio::new()) } else { None },
            hotkey_rec: None,
            pairing: None,
            pair_token: 0,
            snippet: None,
            type_opts: TypeOptions::default(),
            editor: None,
            prev_phase: None,
            title: String::new(),
            more_keys: false,
            flow: Flow { from: f, to: f, at: Instant::now() },
            started: Instant::now(),
            reduced_motion: mode == Mode::Shot || cx.reduce_motion(),
            overlay: None,
            overlay_pending: false,
            overlay_w: 0.,
            alert_view: None,
            alert: None,
            confirming: None,
            demo_dialog: None,
            focus: cx.focus_handle(),
            primary_focus: cx.focus_handle(),
            body_scroll: ScrollHandle::default(),
            state,
            _subs: subs,
        }
    }

    /// Follow the controller's state (live mode).
    pub fn watch(&mut self, mut rx: tokio::sync::watch::Receiver<UiState>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while rx.changed().await.is_ok() {
                let s = rx.borrow_and_update().clone();
                let stopped = s.stopped;
                if this
                    .update(cx, |v, cx| {
                        v.state = s;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                if stopped {
                    cx.update(|cx| cx.quit());
                    break;
                }
            }
        })
        .detach();
    }

    /// The alert the pill shows now.
    pub fn alert(&self) -> Option<copy::PillAlert> {
        self.alert.as_ref().filter(|(_, until)| Instant::now() < *until).map(|(a, _)| a.clone())
    }

    /// Put `a` in the pill for its few seconds.
    fn show_alert(&mut self, a: copy::PillAlert, cx: &mut Context<Self>) {
        let secs = Duration::from_secs_f32(a.secs);
        self.alert = Some((a, Instant::now() + secs));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(secs + Duration::from_millis(20)).await;
            // A newer alert has its own timer: only drop what has run out.
            let _ = this.update(cx, |v, cx| {
                if v.alert.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
                    v.alert = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cue(&self, c: Cue) {
        if self.state.prefs.sounds
            && let Some(a) = &self.audio
        {
            a.play(c);
        }
    }

    /// Side effects of state changes: sounds, the line animation, the
    /// overlay window, the title, controller-requested confirmations.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.state;
        let now_cap = banner::is_captured(&s.phase);
        if let Some(was) = self.prev_phase.replace(s.phase.clone()) {
            let was_cap = banner::is_captured(&was);
            let auto = matches!(s.phase, Phase::AutoReleased { .. });
            if !was_cap && now_cap {
                self.cue(Cue::Capture);
            } else if was_cap && !now_cap {
                self.cue(if auto { Cue::Warning } else { Cue::Release });
            } else if auto && !matches!(was, Phase::AutoReleased { .. }) {
                self.cue(Cue::Warning);
            }
        }
        let target = if now_cap { 1. } else { 0. };
        if self.flow.to != target {
            let cur = self.flow.value(self.reduced_motion);
            self.flow = Flow { from: cur, to: target, at: Instant::now() };
        }

        let title = copy::window_title(&self.state);
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }

        if self.mode != Mode::Shot {
            // What changed that someone not looking at this window should
            // know: said in the pill for a few seconds.
            let view = copy::AlertView::of(&self.state);
            if self.alert_view.as_ref() != Some(&view) {
                if let Some(a) = self.alert_view.as_ref().and_then(|was| copy::pill_alert(was, &view)) {
                    self.show_alert(a, cx);
                }
                self.alert_view = Some(view);
            }
            if now_cap || self.alert.as_ref().is_some_and(|(_, until)| Instant::now() >= *until) {
                self.alert = None;
            }
            // The pill's window: full width for the blue pill, as wide as
            // the pill for an alert, none otherwise.
            let want = if now_cap { Some(overlay::W) } else { self.alert.as_ref().map(|(a, _)| overlay::alert_width(a)) };
            if let Some(h) = self.overlay.take_if(|_| want != Some(self.overlay_w)) {
                cx.defer(move |cx| {
                    let _ = h.update(cx, |_, window, _| window.remove_window());
                });
            }
            if let Some(w) = want
                && self.overlay.is_none()
                && !self.overlay_pending
            {
                self.overlay_pending = true;
                self.overlay_w = w;
                let main = cx.entity();
                cx.defer(move |cx| {
                    let h = overlay::open(main.clone(), w, cx);
                    main.update(cx, |v, cx| {
                        v.overlay_pending = false;
                        v.overlay = h;
                        // Released, or the alert gone, while it was opening?
                        cx.notify();
                    });
                });
            }
        }

        if let Some(name) = self.state.confirm_request.clone()
            && self.confirming.as_ref() != Some(&name)
        {
            self.open_confirm(name, true, window, cx);
        }
        if let Some(which) = self.demo_dialog.take() {
            match which {
                "clipboard" => self.open_type_preview(DEMO_CLIP.to_string(), Source::Clipboard, window, cx),
                "type-text" => self.open_type_preview(DEMO_FILE.to_string(), Source::File("restart-pumps.sh".into()), window, cx),
                // Longer than the preview shows at once: its box scrolls.
                "type-text-long" => self.open_type_preview(DEMO_FILE.repeat(3), Source::File("restart-pumps.sh".into()), window, cx),
                "confirm" => self.open_confirm("Login".into(), false, window, cx),
                "focus" => self.primary_focus.focus(window, cx),
                "more" => self.more_keys = true,
                "settings" => self.open_settings(window, cx),
                "help" => self.open_help(window, cx),
                "hotkey-record" => {
                    self.open_settings(window, cx);
                    super::settings::demo_recording(self, window, cx, Some("“A” on its own would stop working for typing. Add Ctrl, Alt or ⌘/Win."));
                }
                "macro-editor" => self.open_macro_editor(None, window, cx),
                "macro-step-edit" => self.open_macro_editor(Some(0), window, cx),
                "settings-keys" => self.confirm_key_store(KeyBackend::Keychain, window, cx),
                "keys-save" => {
                    self.open_settings(window, cx);
                    self.open_save_backup(window, cx);
                }
                "keys-load" => {
                    self.open_settings(window, cx);
                    self.open_load_backup("HIDCast keys.hidcastkeys".into(), window, cx);
                }
                "pair-qr" => {
                    self.open_settings(window, cx);
                    if let (Some(id), Some(name)) = (self.state.target_dev_id, self.state.target.clone()) {
                        self.open_pair_phone(id, name, window, cx);
                    }
                }
                // From the view of the receiver plugged in here.
                "usb-pair" => {
                    if let Some(v) = self.state.pairing.clone() {
                        self.open_pair_phone(v.dev_id, v.name, window, cx);
                    }
                }
                // As in use: on top of Settings.
                "receivers" => {
                    self.open_settings(window, cx);
                    self.open_receivers(window, cx);
                }
                _ => {}
            }
        }
    }

    fn animating(&mut self, cx: &App) -> bool {
        if self.mode != Mode::Shot {
            self.reduced_motion = cx.reduce_motion();
        }
        if self.reduced_motion {
            return false;
        }
        // The receiver view's cable moves too.
        self.flow.running()
            || banner::is_captured(&self.state.phase)
            || self.state.phase == Phase::Searching
            || usb_view::ui_mode(&self.state) == UiMode::LocalReceiver
    }

    /// For the continuous motions: seconds since the window opened, and
    /// whether to draw them static.
    pub(super) fn motion(&self) -> (f32, bool) {
        (self.started.elapsed().as_secs_f32(), self.reduced_motion)
    }
}

pub fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

const DEMO_CLIP: &str = "operator\tLine 4 / Station 2\nsetpoint=72.5";
/// A canned file for the "type-text" shot (with characters en-US can't type).
const DEMO_FILE: &str = "#!/bin/sh\n# Restart the pumps on line 4 – café shift\nsystemctl restart pump@1\nsystemctl restart pump@2\n\nsleep 5\nsystemctl status 'pump@*' --no-pager\n";

impl Render for HidcastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        if self.animating(cx) {
            window.request_animation_frame();
        }
        let p = Palette::get(cx);
        let s = self.state.clone();
        let local = usb_view::ui_mode(&s) == UiMode::LocalReceiver;
        let body: AnyElement = if local {
            self.usb_view(&s, &p, window, cx).into_any_element()
        } else if !s.capture.permissions.is_empty() {
            self.permissions(&s, &p, cx).into_any_element()
        } else if s.phase == Phase::NoReceivers && s.receivers.is_empty() && s.local_device.is_none() && s.local_job.is_none() {
            self.empty(&s, &p, cx).into_any_element()
        } else {
            self.main(&s, &p, window, cx).into_any_element()
        };

        if window.focused(cx).is_none() {
            self.focus.focus(window, cx);
        }
        div()
            .id("hidcast")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &super::FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &super::FocusPrev, window, cx| window.focus_prev(cx)))
            .on_action(cx.listener(|this, _: &super::Help, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_help(window, cx);
                }
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let usable = this.state.link_up && this.state.typing.is_none() && this.state.macro_progress.is_none();
                if usable && let Some(path) = paths.paths().first() {
                    let path = path.clone();
                    this.type_file(&path, window, cx);
                }
            }))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .text_color(p.text)
            .text_size(px(size::BODY))
            .bg(p.surface)
            .child(self.header(&s, local, &p, cx))
            .child(widgets::scroll_body("body", &self.body_scroll, MARGIN, body).flex_1().min_h_0())
            .child(if local { self.usb_footer(&s, &p).into_any_element() } else { self.footer(&s, &p).into_any_element() })
    }
}

// ------------------------------------------------------------------ header ---

impl HidcastView {
    /// The logo and wordmark, then what belongs to the receiver: the picker,
    /// its signal and "identify" (remote view), or "identify" alone for a
    /// running receiver plugged in here (`local`), then help and settings.
    fn header(&self, s: &UiState, local: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let cmd = self.cmd.clone();
        // The ones the last search found come first: with many saved, the
        // one to pick is otherwise somewhere in the middle.
        let mut receivers = s.receivers.clone();
        receivers.sort_by_key(|r| !r.in_range);
        let others = s.others_in_range.clone();
        let scanning = s.scanning;
        let name = s.target.clone().unwrap_or_else(|| "Choose a receiver".into());
        let linked = s.link_up;
        let pp = *p;

        let picker = Button::new("receiver")
            .ghost()
            .dropdown_caret(true)
            .accessibility_label("Receiver")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().max_w(px(190.)).truncate().font_weight(FontWeight::MEDIUM).child(name))
                    .when(s.target.is_some(), |d| d.child(widgets::dot(if linked { theme::green() } else { p.cap_edge }, 7.))),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for r in &receivers {
                    let c = cmd.clone();
                    let id = r.dev_id;
                    let (name, range, layout) = (r.name.clone(), r.in_range, r.layout.name().to_string());
                    let connected = r.selected && linked;
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w(px(200.))
                                .child(div().flex_1().child(name.clone()))
                                .child(div().text_color(pp.muted).text_size(px(size::SMALL)).child(if connected {
                                    "Connected".to_string()
                                } else if range {
                                    "In range".to_string()
                                } else {
                                    layout.clone()
                                }))
                                .child(widgets::dot(if range { theme::green() } else { pp.cap_edge }, 7.))
                        })
                        .checked(r.selected)
                        .on_click(move |_, _, _| c.send(UiCommand::SelectReceiver(id))),
                    );
                }
                if !others.is_empty() {
                    menu = menu.separator().label(format!("Nearby, not set up: {}", others.join(", ")));
                }
                let c = cmd.clone();
                menu.separator().item(
                    PopupMenuItem::new(if scanning { "Searching…" } else { "Search again" })
                        .disabled(scanning)
                        .on_click(move |_, _, _| c.send(UiCommand::Rescan)),
                )
            });

        let bars = s.signal_bars();
        let sig_tip = s.signal_tip();
        let cmd = self.cmd.clone();
        // The same lamp in both views: over Bluetooth, or over USB for a
        // running receiver plugged in here.
        let local_running = local && s.local_job.is_none() && s.local_device.as_ref().is_some_and(|d| d.is_running());
        let identify = Button::new("identify")
            .ghost()
            .icon(Icon::empty().path(assets::ICON_IDENTIFY))
            .tooltip("Identify: blink the receiver's light")
            .accessibility_label("Identify receiver")
            .disabled(!local && !s.link_up)
            .on_click(move |_, _, _| cmd.send(if local { UiCommand::IdentifyLocal } else { UiCommand::Identify }));
        let brand = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .child(img(assets::mark(p.dark)).size(px(30.)))
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("HIDCast"));

        // One bar for what the header can do: the receiver's controls, then
        // help and settings, with a short line between each.
        let mut tools: Vec<AnyElement> = Vec::new();
        if !local && !s.receivers.is_empty() {
            tools.push(picker.into_any_element());
        }
        if !local && s.target.is_some() {
            tools.push(
                div()
                    .id("signal")
                    .px(px(8.))
                    .py(px(6.))
                    .when(!s.link_up, |d| d.opacity(0.45))
                    .child(widgets::signal_bars(bars, p))
                    .tooltip(move |window, cx| Tooltip::new(sig_tip.clone()).build(window, cx))
                    .into_any_element(),
            );
        }
        if local_running || (!local && s.target.is_some()) {
            tools.push(identify.into_any_element());
        }
        tools.push(
            Button::new("help-btn")
                .ghost()
                .icon(Icon::empty().path(assets::ICON_HELP))
                .tooltip("Help (F1)")
                .accessibility_label("Help")
                .on_click(cx.listener(|this, _, window, cx| this.open_help(window, cx)))
                .into_any_element(),
        );
        tools.push(
            Button::new("settings-btn")
                .ghost()
                .icon(IconName::Settings)
                .tooltip("Settings")
                .accessibility_label("Settings")
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
                .into_any_element(),
        );
        let mut bar = widgets::well(p).flex().flex_none().items_center().gap(px(2.)).p(px(2.)).rounded(px(theme::radius::CONTROL + 3.)).bg(p.raised);
        for (i, tool) in tools.into_iter().enumerate() {
            bar = bar.when(i > 0, |d| d.child(div().flex_none().w(px(1.)).h(px(14.)).bg(p.hairline))).child(tool);
        }

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(HEADER))
            .px(px(MARGIN))
            .child(brand)
            .child(div().flex_1())
            .child(bar)
    }

}

// -------------------------------------------------------------------- main ---

impl HidcastView {
    fn main(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The console: the hero panel (the connection and the one action),
        // then the tools as one group of rows, each named in the same
        // column.
        div()
            .flex()
            .flex_col()
            // At least as high as the window has room: the tools' group
            // takes what the hero leaves, so the macros have the room down
            // to the footer and no bare ground shows under them.
            .min_h_full()
            .px(px(MARGIN))
            .pt(px(BODY_TOP))
            .pb(px(MARGIN))
            .child(self.hero(s, p))
            .child(self.notices(s, p))
            .child(
                widgets::group(p)
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .mt(px(12.))
                    .child(self.type_text(s, p, window, cx))
                    .child(widgets::hairline(p))
                    .child(self.send_keys(s, p, cx))
                    .child(widgets::hairline(p))
                    .child(self.macros(s, p, window, cx)),
            )
    }

    /// What the hero panel signals: lit while in control, red when control
    /// came back on its own, is about to, or the receiver refused the key.
    fn hero_signal(s: &UiState) -> Signal {
        let captured = banner::is_captured(&s.phase);
        if matches!(s.phase, Phase::AutoReleased { .. }) || (captured && !s.link_up) || (s.phase == Phase::Searching && s.link_refused) {
            Signal::Fault
        } else if captured {
            Signal::Live
        } else {
            Signal::Calm
        }
    }

    /// The hero panel: the route diagram, the state (a light, the heading,
    /// one sentence), the primary button and, on the strip under it, the
    /// shortcut that does the same (in the command layer: the keys that may
    /// follow). The panel's colour is the state ([`Self::hero_signal`]).
    /// Every slot has a fixed height, so the hero is [`hero::H`] tall in
    /// every state and nothing below it moves when the state changes.
    fn hero(&self, s: &UiState, p: &Palette) -> impl IntoElement {
        let captured = banner::is_captured(&s.phase);
        let signal = Self::hero_signal(s);
        let look = p.panel(signal);
        let mode = match s.phase {
            Phase::Captured | Phase::CommandLayer => RouteMode::Captured,
            Phase::Released | Phase::Pending | Phase::AutoReleased { .. } if s.link_up => RouteMode::Released,
            _ => RouteMode::Searching,
        };
        let r = Route {
            mode,
            flow: self.flow.value(self.reduced_motion),
            t: self.started.elapsed().as_secs_f32(),
            reduced_motion: self.reduced_motion,
            link_ok: s.link_up,
            cable: if s.link_refused && !s.link_up { route::Cable::NoKey } else { route::Cable::Grey },
            signal,
        };
        let target = s.target.clone().unwrap_or_else(|| "Receiver".into());

        let route_slot = div().flex_none().h(px(hero::ROUTE)).child(route::route(
            r,
            copy::host_title(s.platform),
            &target,
            copy::target_node_label(s),
            copy::target_node_tip(s),
            p,
        ));
        let (title, tone) = copy::hero_heading(s);
        // The state's light, in its own slot before the heading: a tick or
        // a warning sign where the heading has one, else a light as the
        // receiver's own (lit in the panel's colour).
        let lamp: AnyElement = match tone {
            copy::Tone::Ok => Icon::new(IconName::CircleCheck).size(px(20.)).text_color(theme::green()).into_any_element(),
            copy::Tone::Problem => Icon::new(IconName::TriangleAlert).size(px(20.)).text_color(theme::red()).into_any_element(),
            copy::Tone::Plain => match p.signal(signal) {
                Some(c) => widgets::light(c, true).into_any_element(),
                None => widgets::light(p.cap_edge, false).into_any_element(),
            },
        };
        let heading = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .h(px(hero::HEADING))
            .mt(px(hero::HEADING_GAP))
            .text_size(px(size::TITLE))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(px(hero::HEADING))
            .child(div().flex().flex_none().items_center().justify_center().size(px(20.)).child(lamp))
            .child(div().min_w_0().truncate().child(title));

        // The one primary action. While in control it can't be clicked (the
        // mouse is on the other computer), so it is greyed out and keeps its
        // label: the shortcut under it is the way back.
        let cmd = self.cmd.clone();
        // Waiting for keys to be let go: the button takes the request back.
        let pending = s.phase == Phase::Pending;
        let can_take = s.capture.running && s.link_up && !captured && s.control_blocked.is_none();
        let label = if pending { copy::CANCEL } else { copy::TAKE_CONTROL };
        let enabled = pending || can_take;
        let disabled_why: Option<String> = if enabled || captured {
            None
        } else if !s.capture.running {
            Some("Input capture is off on this computer.".into())
        } else if let Some(why) = &s.control_blocked {
            Some(why.clone())
        } else {
            Some("Not connected to the receiver yet.".into())
        };
        let btn = Button::new("primary")
            .track_focus(&self.primary_focus)
            .primary()
            .large()
            .label(label)
            .h(px(hero::BUTTON))
            .w_full()
            .rounded(px(theme::radius::WELL))
            .text_size(px(size::HEADING))
            .disabled(!enabled)
            // In control it stands by: a bar in the panel's own colour.
            .when(captured, |b| b.bg(look.deck).border_1().border_color(look.seam))
            .when_some(disabled_why, |b, why| b.tooltip(why))
            .on_click(move |_, _, _| cmd.send(if pending { UiCommand::Release } else { UiCommand::Capture }));
        let button_slot = div().flex().flex_none().items_center().h(px(hero::BUTTON)).mt(px(hero::BUTTON_GAP)).child(btn);

        // The shortcut that does the same, in small under the button.
        let mut caps = s.hotkey_caps.keys.clone();
        if caps.is_empty() {
            caps = vec![s.hotkey_short.clone()];
        }
        let in_control = s.phase == Phase::Captured;
        let command = s.phase == Phase::CommandLayer && s.link_up;
        let does = if captured { copy::RETURN_CONTROL } else { label };
        let usable = captured || enabled;
        let keys = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(hero::KEYS))
            .mt(px(hero::KEYS_GAP))
            .px(px(hero::PAD))
            .overflow_hidden()
            .rounded_b(px(widgets::panel_inner_radius()))
            .border_t_1()
            .border_color(look.seam)
            .bg(look.deck)
            .text_size(px(size::SMALL));
        let keys = if command {
            // The shortcut was pressed: the one key that may follow, each
            // with what it does. In the text colour, as it is what to read now.
            keys.gap(px(14.)).text_color(p.text).children(copy::command_line(s).into_iter().map(|(k, what)| {
                div().flex().flex_none().items_center().gap(px(6.)).child(keycap(k, CapSize::Small, CapOn::Surface, p)).child(div().whitespace_nowrap().child(what))
            }))
        } else {
            keys.gap(px(6.))
                // In control, the way back is what there is to read.
                .text_color(if in_control { p.text } else { p.muted })
                .when(!usable, |d| d.opacity(0.5))
                .child(format!("{does}:"))
                .child(keycaps(&caps, CapSize::Small, CapOn::Surface, p))
                .when(in_control, |d| d.child("then").child(keycap("Esc", CapSize::Small, CapOn::Surface, p)))
        };

        let face = div()
            .flex()
            .flex_col()
            .flex_none()
            .px(px(hero::PAD))
            .pt(px(hero::TOP))
            .child(route_slot)
            .child(heading)
            .child(self.detail(s, p))
            .child(button_slot);
        // In control the panel's edge breathes as the receiver's light does,
        // from the moment control was taken.
        let breath = if signal == Signal::Live && !self.reduced_motion { theme::breath(self.flow.at.elapsed().as_secs_f32()) } else { 1. };
        widgets::panel_lit(
            signal,
            breath,
            p,
            div().id("hero").flex().flex_col().flex_none().h(px(hero::H - 2. * widgets::PANEL_EDGE)).child(face).child(keys),
        )
    }

    /// The hero's fixed-height box under the heading: one sentence.
    fn detail(&self, s: &UiState, p: &Palette) -> Div {
        let boxed = div().flex().flex_col().flex_none().h(px(hero::DETAIL)).mt(px(hero::DETAIL_GAP)).overflow_hidden();
        // Red: control came back on its own, or is about to.
        let problem = matches!(s.phase, Phase::AutoReleased { .. }) || (banner::is_captured(&s.phase) && !s.link_up);
        boxed.child(
            div()
                .line_height(px(hero::DETAIL / 2.))
                .line_clamp(2)
                .text_color(if problem { theme::red() } else { p.muted })
                .children(copy::link_line(s)),
        )
    }

    /// Quiet problems: capture off, secure input, a controller error.
    fn notices(&self, s: &UiState, p: &Palette) -> impl IntoElement {
        let mut lines: Vec<(String, bool)> = Vec::new();
        if let Some(e) = &s.capture.error {
            lines.push((format!("Input capture is off: {e}. Restart HIDCast to try again."), false));
        }
        if s.capture.secure_input {
            lines.push((
                "A password field or a terminal setting is hiding keys from HIDCast (Secure Input). Close it to take control.".into(),
                false,
            ));
        }
        if let Some(e) = &s.last_error {
            lines.push((e.clone(), true));
        }
        let cmd = self.cmd.clone();
        let ground = if lines.is_empty() { div() } else { widgets::notice(Signal::Fault, p).mt(px(12.)) };
        ground.flex().flex_col().gap(px(8.)).children(lines.into_iter().enumerate().map(
            move |(i, (text, dismiss))| {
                let c = cmd.clone();
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(div().pt(px(1.)).child(Icon::new(IconName::CircleAlert).size(px(15.)).text_color(theme::red())))
                    // `min_w_0`: a long line wraps instead of running out of the window.
                    .child(div().flex_1().min_w_0().text_color(p.text).child(text))
                    .when(dismiss, |d| {
                        d.child(
                            Button::new(("dismiss", i))
                                .ghost()
                                .ctl_ghost()
                                .label("Dismiss")
                                .on_click(move |_, _, _| c.send(UiCommand::ClearError)),
                        )
                    })
            },
        ))
    }

    /// `blocked`: why nothing can be sent now ([`copy::send_blocked`]); the
    /// button is off and says so.
    fn soft_button(&self, id: impl Into<ElementId>, k: &SoftKeyEntry, enabled: bool, blocked: Option<&'static str>) -> Button {
        let cmd = self.cmd.clone();
        let keys = k.chord.clone();
        // A key of the other computer's keyboard: shaped as one.
        Button::new(id)
            .outline()
            .ctl_key()
            .border_b_2()
            .label(k.label.clone())
            .disabled(!enabled || blocked.is_some())
            .when(blocked.is_none() && !k.hint.is_empty(), |b| b.tooltip(k.hint.clone()))
            .when_some(blocked, |b, why| b.tooltip(why))
            .on_click(move |_, _, _| cmd.send(UiCommand::SendSoftKey(keys.clone())))
    }

    fn send_keys(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let on = s.link_up;
        let blocked = copy::send_blocked(s).filter(|_| on);
        let os = s.effective_os;
        let soft = soft_keys(os);
        // The user's most-used keys (ranked by the controller), else the defaults.
        let row: Vec<SoftKeyEntry> = if s.send_row.is_empty() { soft.iter().filter(|k| k.primary).cloned().collect() } else { s.send_row.clone() };
        let primary: Vec<&SoftKeyEntry> = row.iter().collect();
        let mut col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // Why every button below is off, where it can't be missed.
            .when_some(blocked, |d, why| d.child(div().flex().items_center().min_h(px(widgets::TOOL_LINE_H)).pb(px(4.)).text_color(p.muted).child(why)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.))
                    .min_h(px(widgets::TOOL_LINE_H))
                    .children(primary.iter().map(|k| self.soft_button(SharedString::from(format!("sk-{}", k.label)), k, on, blocked))),
            );
        let open = self.more_keys;
        col = col.child(
            div().flex().mt(px(6.)).ml(px(-8.)).child(
                Button::new("more-keys")
                    .ghost()
                    .ctl_ghost()
                    .icon(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }))
                    .label("More keys")
                    .aria_expanded(open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.more_keys = !this.more_keys;
                        cx.notify();
                    })),
            ),
        );
        if open {
            for g in soft_key_groups(os) {
                // Everything not already in the row (by what it sends: BIOS F2 / F10…).
                let keys: Vec<&SoftKeyEntry> = soft.iter().filter(|k| k.group == g && !primary.iter().any(|pk| pk.chord == k.chord)).collect();
                if keys.is_empty() {
                    continue;
                }
                let title = g.clone();
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .mt(px(10.))
                        .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(title))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(keys.into_iter().map(|k| {
                            self.soft_button(SharedString::from(format!("sk-{}-{}", k.group, k.label)), k, on, blocked)
                        }))),
                );
            }
        }
        tool_row(widgets::tool_label("Send keys", p).into_any_element(), col)
    }

    fn macros(&mut self, s: &UiState, p: &Palette, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "this receiver".into());
        let view = cx.entity().downgrade();
        let edit = Button::new("macros-edit").outline().ctl().label("Edit").on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| this.open_macro_editor(None, window, cx));
        });
        // The tool's name with its one command under it, then the macros
        // as rows in the tools' column.
        let label = div().flex().flex_col().flex_none().gap(px(4.)).child(widgets::tool_label("Macros", p)).child(div().flex().child(edit));
        let mut list = div().flex().flex_col().flex_1().min_w_0();
        if s.macros.is_empty() {
            list = list.child(
                div().flex().items_center().min_h(px(widgets::TOOL_LINE_H)).text_color(p.muted).child(format!("No macros for {target} yet. Choose Edit to add one.")),
            );
        }
        for (i, m) in s.macros.iter().enumerate() {
            if i > 0 {
                list = list.child(div().h(px(1.)).bg(p.hairline));
            }
            list = list.child(self.macro_row(i, m, s, p, cx));
        }
        // A row is taller than the label's line: the first row's text sits
        // on that line all the same.
        tool_row(label.into_any_element(), list.mt(px(-(MACRO_ROW - widgets::TOOL_LINE_H) / 2.)))
    }

    fn macro_row(&self, i: usize, m: &MacroView, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let running = s.macro_progress.as_ref().filter(|pr| pr.name == m.name);
        let busy = s.macro_progress.is_some() || s.typing.is_some();
        let compact = s.hotkey_caps.compact();
        let mut row = div()
            .id(("macro", i))
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(MACRO_ROW))
            .child(div().flex_1().min_w_0().truncate().child(m.name.clone()))
            .when_some(m.slot, |d, n| {
                d.child(
                    div()
                        .id(("slot", i))
                        .flex()
                        .gap(px(3.))
                        .child(keycap(compact.clone(), CapSize::Small, CapOn::Surface, p))
                        .child(keycap(n.to_string(), CapSize::Small, CapOn::Surface, p))
                        .tooltip(move |window, cx| Tooltip::new(format!("Command layer: the shortcut, then {n}")).build(window, cx)),
                )
            });
        if let Some(pr) = running {
            let f = if pr.total == 0 { 0. } else { pr.done as f32 / pr.total as f32 };
            let cmd = self.cmd.clone();
            row = row
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w(px(96.))
                        .child(div().flex_1().h(px(4.)).rounded_full().bg(p.hairline).child(div().h_full().rounded_full().bg(p.text).w(relative(f))))
                        .child(div().text_size(px(size::SMALL)).text_color(p.muted).font_features(theme::tabular()).child(format!("{}/{}", pr.done, pr.total))),
                )
                .child(Button::new(("cancel", i)).outline().ctl().label("Cancel").on_click(move |_, _, _| cmd.send(UiCommand::CancelMacro)));
        } else {
            let blocked = copy::send_blocked(s).filter(|_| s.link_up);
            let tip = match (&m.problem, blocked) {
                (Some(pr), _) => format!("Can't run on this target: {pr}"),
                (None, Some(why)) => why.to_string(),
                (None, None) => m.description.join("\n"),
            };
            let ok = s.link_up && !busy && m.problem.is_none() && blocked.is_none();
            let name = m.name.clone();
            let confirm = m.needs_confirm;
            let view = cx.entity().downgrade();
            let cmd = self.cmd.clone();
            row = row.child(
                Button::new(("run", i))
                    .outline()
                    .ctl()
                    .label("Run")
                    .disabled(!ok)
                    .tooltip(tip)
                    .on_click(move |_, window, cx| {
                        if confirm {
                            let n = name.clone();
                            let _ = view.update(cx, |this, cx| this.open_confirm(n, false, window, cx));
                        } else {
                            cmd.send(UiCommand::RunMacro(name.clone()));
                        }
                    }),
            );
        }
        row
    }
}

/// A macro's row (px).
const MACRO_ROW: f32 = 38.;
/// Above the first panel of the body (px): room for the light a live panel
/// throws, which the scrolling body would otherwise cut off at its top.
pub const BODY_TOP: f32 = widgets::PANEL_GLOW + 4.;

/// One tool of the group under the hero: its name in the label column,
/// what it offers in the column next to it.
fn tool_row(label: AnyElement, tools: Div) -> Div {
    div().flex().items_start().gap(px(TOOL_GAP)).px(px(hero::PAD)).py(px(12.)).child(label).child(tools)
}
/// Between a tool's label column and its controls (px).
pub const TOOL_GAP: f32 = 6.;

// ----------------------------------------------------------------- dialogs ---

impl HidcastView {
    /// "Run “Login” on the HIDCast receiver?" `from_controller`: the command layer asked.
    fn open_confirm(&mut self, name: String, from_controller: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.confirming = Some(name.clone());
        let s = &self.state;
        let steps = s.macros.iter().find(|m| m.name == name).map(|m| m.description.clone()).unwrap_or_default();
        let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "the target".into());
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        let view = cx.entity().downgrade();
        let decided = Rc::new(std::cell::Cell::new(false));
        window.open_dialog(cx, move |dialog, _, _| {
            let (c1, c2, c3) = (cmd.clone(), cmd.clone(), cmd.clone());
            let (v1, v2, v3) = (view.clone(), view.clone(), view.clone());
            let (n1, d1, d2, d3) = (name.clone(), decided.clone(), decided.clone(), decided.clone());
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Run “{name}” on {target}?")))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().text_color(p.muted).child("It sends these steps, in order:"))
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
                        ),
                )
                .on_close(move |_, _, cx| {
                    if !d3.get() && from_controller {
                        c3.send(UiCommand::DismissConfirm);
                    }
                    let _ = v3.update(cx, |this, _| this.confirming = None);
                })
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("confirm-cancel").ctl().label("Cancel").on_click(move |_, window, cx| {
                            d1.set(true);
                            if from_controller {
                                c1.send(UiCommand::DismissConfirm);
                            }
                            let _ = v1.update(cx, |this, _| this.confirming = None);
                            window.close_dialog(cx);
                        }))
                        .child(Button::new("confirm-run").ctl().primary().label("Run").on_click(move |_, window, cx| {
                            d2.set(true);
                            c2.send(UiCommand::RunMacro(n1.clone()));
                            let _ = v2.update(cx, |this, _| this.confirming = None);
                            window.close_dialog(cx);
                        })),
                )
        });
    }

}

impl HidcastView {
    /// "Move your keys to the system keychain?"
    pub(super) fn confirm_key_store(&mut self, to: KeyBackend, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.key_store.backend == Some(to) && self.mode != Mode::Shot {
            return;
        }
        let n = self.state.receivers.len();
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        let (title, body) = match to {
            KeyBackend::Keychain => (
                "Keep keys in the system keychain?",
                "HIDCast moves your receivers' keys out of the key file into the system keychain. The keychain may ask for your password when HIDCast starts or after an update.",
            ),
            KeyBackend::File => (
                "Keep keys in a key file?",
                "HIDCast moves your receivers' keys out of the system keychain into a file that only you can read. No more password prompts, but any program running as you can read it.",
            ),
        };
        let keys = match n {
            0 => "You have no receivers yet.".to_string(),
            1 => "1 key will be moved.".to_string(),
            n => format!("{n} keys will be moved."),
        };
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            dialog
                .w(px(420.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().flex().flex_col().gap(px(8.)).child(div().child(body)).child(div().text_color(p.muted).child(keys.clone())))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("ks-cancel").ctl().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("ks-go").ctl().primary().label("Move keys").on_click(move |_, window, cx| {
                            c.send(UiCommand::SetKeyStore(to));
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

pub(super) fn mono_font() -> SharedString {
    if cfg!(target_os = "macos") {
        "Menlo".into()
    } else if cfg!(windows) {
        "Consolas".into()
    } else {
        "DejaVu Sans Mono".into()
    }
}

// ------------------------------------------------------------ other screens ---

/// Privacy & Security, without an anchor: anchored deep links (e.g.
/// `?Privacy_Accessibility`) open a blank page on recent macOS versions.
const PREFS_PRIVACY: &str = "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension";

#[derive(Clone, Copy)]
enum StepAction {
    /// Ask the OS (system dialog with its own "Open System Settings").
    Request,
}

impl HidcastView {
    fn permissions(&self, s: &UiState, p: &Palette, _cx: &mut Context<Self>) -> impl IntoElement {
        let mac = s.platform == KeyPlatform::Mac;
        // (title, body, optional (button label, settings URL))
        type Step = (String, String, Option<StepAction>);
        let mut steps: Vec<Step> = Vec::new();
        let who = if s.packaged {
            "Click Allow. macOS asks to open System Settings; choose Open System Settings, then switch on HIDCast under Accessibility. HIDCast notices straight away."
        } else {
            "Click Allow, choose Open System Settings, then switch on the app you started HIDCast from (Terminal, iTerm or your editor), or HIDCast if it is listed."
        };
        // Accessibility covers everything HIDCast needs on macOS (it also
        // allows listening to events), so there is one step, not two.
        if s.capture.permissions.iter().any(|p| matches!(p, PermissionProblem::InputMonitoring | PermissionProblem::Accessibility)) {
            steps.push(("Allow Accessibility".into(), who.into(), Some(StepAction::Request)));
        }
        for pr in &s.capture.permissions {
            if let PermissionProblem::Other(t) = pr {
                steps.push(("Give HIDCast access to input devices".into(), t.clone(), None));
            }
        }
        let n = steps.len() + 1;
        let cmd = self.cmd.clone();
        let host = copy::host(s.platform);
        let num = |i: usize| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded_full()
                .border_1()
                .border_color(p.cap_edge)
                .text_size(px(size::SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .font_features(theme::tabular())
                .child(i.to_string())
        };
        let mut list = div().flex().flex_col().gap(px(20.)).mt(px(24.));
        for (i, (title, body, action)) in steps.into_iter().enumerate() {
            list = list.child(
                div().flex().gap(px(14.)).child(num(i + 1)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(size::HEADING)).child(title))
                        .child(div().text_color(p.muted).child(body))
                        .when_some(action, |d, action| match action {
                            StepAction::Request => {
                                let cmd = self.cmd.clone();
                                d.child(
                                    div()
                                        .flex()
                                        .gap(px(8.))
                                        .mt(px(8.))
                                        .child(Button::new("allow").primary().ctl().label("Allow…").on_click(move |_, _, _| {
                                            cmd.send(UiCommand::RequestPermissions)
                                        }))
                                        .child(
                                            Button::new("open-privacy")
                                                .outline()
                                                .ctl()
                                                .label("Open Privacy & Security")
                                                .on_click(move |_, _, cx| cx.open_url(PREFS_PRIVACY)),
                                        ),
                                )
                            }
                        }),
                ),
            );
        }
        list = list.child(
            div().flex().gap(px(14.)).child(num(n)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(size::HEADING)).child("Check again"))
                    .child(div().text_color(p.muted).child(if mac {
                        "If HIDCast still can't see the keyboard, quit it (⌘Q) and open it again. macOS applies some changes only after a restart."
                    } else {
                        "If it still fails, quit and reopen HIDCast."
                    }))
                    .child(div().flex().mt(px(8.)).child(
                        Button::new("recheck").ctl().primary().label("Check again").on_click(move |_, _, _| cmd.send(UiCommand::RecheckPermissions)),
                    )),
            ),
        );
        // What it is about on the panel, what to do as a group of steps.
        let intro = div()
            .flex()
            .flex_col()
            .p(px(hero::PAD + 4.))
            .child(div().text_size(px(size::TITLE)).font_weight(FontWeight::SEMIBOLD).line_height(relative(1.2)).child("Allow HIDCast to use the keyboard and mouse"))
            .child(div().mt(px(6.)).text_color(p.muted).child(format!(
                "To send your keyboard and mouse to a receiver, HIDCast needs these permissions. Until then, they stay with {host}."
            )));
        div()
            .flex()
            .flex_col()
            .px(px(MARGIN))
            .pt(px(BODY_TOP))
            .pb(px(MARGIN))
            .child(widgets::panel(Signal::Calm, p, intro))
            .child(widgets::group(p).mt(px(12.)).p(px(hero::PAD + 4.)).child(list.mt(px(0.))))
    }

    fn empty(&self, s: &UiState, p: &Palette, _cx: &mut Context<Self>) -> impl IntoElement {
        let host = copy::host(s.platform);
        let cmd = self.cmd.clone();
        let content = div()
            .flex()
            .flex_col()
            .items_center()
            .px(px(28.))
            .pt(px(56.))
            .pb(px(48.))
            .child(img(assets::mark(p.dark)).size(px(56.)))
            .child(div().mt(px(20.)).text_size(px(size::TITLE)).font_weight(FontWeight::SEMIBOLD).child("No receivers yet"))
            .child(
                div()
                    .mt(px(8.))
                    .max_w(px(360.))
                    .text_center()
                    .text_color(p.muted)
                    .child(format!("A receiver is the HIDCast USB dongle. Plug one into {host} to set it up. Then plug it into the computer you want to control.")),
            )
            .child(
                div()
                    .flex()
                    .mt(px(24.))
                    .child(Button::new("rescan").ctl().outline().label("Search again").on_click(move |_, _, _| cmd.send(UiCommand::Rescan))),
            );
        div().flex().flex_col().px(px(MARGIN)).pt(px(BODY_TOP)).pb(px(MARGIN)).child(widgets::panel(Signal::Calm, p, content))
    }
}

// ------------------------------------------------------------------ footer ---

impl HidcastView {
    fn footer(&self, s: &UiState, p: &Palette) -> impl IntoElement {
        use hidcast_proto::hid::led as l;
        let bit = |b: u8| s.leds.map(|v| v & b != 0);
        let mut usb = Vec::new();
        if let Some(u) = s.usb {
            if !u.usb_configured {
                usb.push("Target not ready");
            } else if u.usb_suspended {
                usb.push("Target asleep");
            } else if u.boot_protocol {
                usb.push("BIOS mode");
            }
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(14.))
            .h(px(34.))
            .px(px(16.))
            .border_t_1()
            .border_color(p.hairline)
            .text_size(px(size::SMALL))
            .text_color(p.muted)
            .when(s.target.is_some(), |d| {
                d.child(widgets::lamp("Caps", bit(l::CAPS_LOCK), p))
                    .child(widgets::lamp("Num", bit(l::NUM_LOCK), p))
                    .child(widgets::lamp("Scroll", bit(l::SCROLL_LOCK), p))
                    .children(usb.into_iter().map(|t| div().child(t)))
            })
            .child(div().flex_1())
            .when(s.target.is_some(), |d| d.child(div().child(s.layout.name().to_string())))
            .child(div().font_features(theme::tabular()).child(format!("HIDCast {}", env!("CARGO_PKG_VERSION"))))
    }
}

impl HidcastView {
    /// The receiver view's footer: the app version, and the receiver's
    /// firmware when known.
    fn usb_footer(&self, s: &UiState, p: &Palette) -> impl IntoElement {
        // One of this computer's receivers has a firmware section in the view.
        let in_view = s.local_job.is_none() && s.local_device.as_ref().is_some_and(|d| d.kind == crate::controller::local::LocalKind::Known);
        let fw = s.local_device.as_ref().filter(|_| !in_view).and_then(|d| d.fw_text());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(14.))
            .h(px(34.))
            .px(px(16.))
            .border_t_1()
            .border_color(p.hairline)
            .text_size(px(size::SMALL))
            .text_color(p.muted)
            .font_features(theme::tabular())
            .when_some(fw, |d, fw| d.child(div().child(format!("Receiver firmware {fw}"))))
            .child(div().flex_1())
            .child(div().child(format!("HIDCast {}", env!("CARGO_PKG_VERSION"))))
    }
}

// ------------------------------------------------------- target settings ---

/// "Target computer" for one receiver: the settings popover and the local
/// receiver panel. Owned data, so it can move into the popover's content
/// closure.
#[derive(Clone)]
pub struct TargetSettings {
    cmd: Cmd,
    dev_id: u64,
    os_override: Option<TargetOs>,
    /// The line under the OS choices.
    os_note: String,
}

pub fn target_settings(cmd: &Cmd, dev_id: u64, s: &UiState) -> TargetSettings {
    TargetSettings { cmd: cmd.clone(), dev_id, os_override: s.os_override, os_note: copy::os_choice_note(s.target_os) }
}

impl TargetSettings {
    /// A receiver plugged in here (the local panel): only its stored
    /// setting means anything, since what it detects now is this computer.
    /// Shown as [`Self::row`], which has no note.
    pub fn stored(cmd: &Cmd, dev_id: u64, os_override: Option<TargetOs>) -> Self {
        TargetSettings { cmd: cmd.clone(), dev_id, os_override, os_note: String::new() }
    }

    fn os_group(&self) -> ButtonGroup {
        let (cmd, id) = (self.cmd.clone(), self.dev_id);
        ButtonGroup::new(("target-os", id))
            .outline()
            .children(OVERRIDE_CHOICES.iter().enumerate().map(|(i, o)| {
                Button::new(("os", i)).ctl_seg().label(copy::os_choice(*o)).selected(self.os_override == *o)
            }))
            .on_click(move |ix: &Vec<usize>, _, _| {
                if let Some(&i) = ix.first() {
                    cmd.send(UiCommand::SetTargetOs { dev_id: id, os: OVERRIDE_CHOICES[i] });
                }
            })
    }

    /// A label / control row (the receiver view): `row(label, value)`. The
    /// choice shown is the whole story there, so no line under it.
    pub fn row(&self, row: impl Fn(&str, AnyElement) -> Div) -> Div {
        row("Target computer", div().flex().child(self.os_group()).into_any_element())
    }

    pub fn render(&self, p: &Palette) -> Div {
        let note = |t: String| div().text_size(px(size::SMALL)).text_color(p.muted).child(t);
        let os = self.os_group();
        let label = |t: &'static str| div().text_color(p.text).child(t);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label("Target computer"))
            .child(div().flex().child(os))
            .when(!self.os_note.is_empty(), |d| d.child(note(self.os_note.clone())))
    }
}
