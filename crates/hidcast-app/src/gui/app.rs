//! The main window: header, the route hero, the primary action, send keys,
//! macros, type clipboard, footer; plus the permission and no-receiver
//! screens and the dialogs.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::assets;
use super::audio::{Audio, Cue};
use super::overlay;
use super::route::{self, Route, RouteMode};
use super::theme::{self, Palette, size};
use super::widgets::{self, CapOn, CapSize, keycap, keycaps};
use crate::controller::macros::{SoftKeyEntry, soft_key_groups, soft_keys};
use crate::controller::target::OVERRIDE_CHOICES;
use crate::controller::{
    ControllerHandle, KeyBackend, KeyPlatform, MacroView, PermissionProblem, Phase, SwapSetting, TargetOs, UiCommand, UiState, banner,
    copy,
};
use gpui_kit::component::input::InputState;
use gpui_kit::component::radio::Radio;
use hidcast_link::Layout;

const FLOW_MS: f32 = 380.;

/// The hero's fixed geometry (px). The sum, [`hero::H`], is the same in
/// every state: nothing below the hero moves when the state changes.
pub mod hero {
    pub const TOP: f32 = 12.;
    pub const ROUTE: f32 = super::route::NODE_H;
    pub const HEADING_GAP: f32 = 18.;
    pub const HEADING: f32 = 28.;
    pub const DETAIL_GAP: f32 = 6.;
    /// Sub-line (two lines) + gap + keys row.
    pub const SUB: f32 = 40.;
    pub const KEYS_GAP: f32 = 10.;
    pub const KEYS: f32 = 52.;
    pub const DETAIL: f32 = SUB + KEYS_GAP + KEYS;
    pub const BUTTON_GAP: f32 = 10.;
    pub const BUTTON: f32 = 36.;
    pub const EMERGENCY_GAP: f32 = 8.;
    pub const EMERGENCY: f32 = 24.;
    pub const H: f32 = TOP + ROUTE + HEADING_GAP + HEADING + DETAIL_GAP + DETAIL + BUTTON_GAP + BUTTON + EMERGENCY_GAP + EMERGENCY;
}
const PREVIEW_CHARS: usize = 240;
/// The captured frame's width, reserved in every state.
pub const FRAME: f32 = 3.;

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

/// The amber line's animation (0 = at this Mac, 1 = reaches the target).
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
    mode: Mode,
    pub state: UiState,
    audio: Option<Audio>,
    muted: bool,
    prev_phase: Option<Phase>,
    title: String,
    more_keys: bool,
    flow: Flow,
    started: Instant,
    reduced_motion: bool,
    overlay: Option<WindowHandle<overlay::OverlayView>>,
    overlay_pending: bool,
    /// The macro whose confirmation dialog is open.
    confirming: Option<String>,
    /// Open this dialog on the first frame (shots).
    pub demo_dialog: Option<&'static str>,
    /// Shots: render the settings popover open.
    settings_open: bool,
    /// The window root (so Tab works before anything has focus).
    focus: FocusHandle,
    /// The primary button.
    primary_focus: FocusHandle,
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
            muted: false,
            prev_phase: None,
            title: String::new(),
            more_keys: false,
            flow: Flow { from: f, to: f, at: Instant::now() },
            started: Instant::now(),
            reduced_motion: mode == Mode::Shot || cx.reduce_motion(),
            overlay: None,
            overlay_pending: false,
            confirming: None,
            demo_dialog: None,
            focus: cx.focus_handle(),
            settings_open: false,
            primary_focus: cx.focus_handle(),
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

    fn cue(&self, c: Cue) {
        if !self.muted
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
            if now_cap && self.overlay.is_none() && !self.overlay_pending {
                self.overlay_pending = true;
                let main = cx.entity();
                cx.defer(move |cx| {
                    let h = overlay::open(main.clone(), cx);
                    main.update(cx, |v, cx| {
                        v.overlay_pending = false;
                        v.overlay = h;
                        // Released while it was opening?
                        cx.notify();
                    });
                });
            } else if !now_cap && let Some(h) = self.overlay.take() {
                cx.defer(move |cx| {
                    let _ = h.update(cx, |_, window, _| window.remove_window());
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
                "clipboard" => self.open_clipboard(Some(DEMO_CLIP.to_string()), window, cx),
                "confirm" => self.open_confirm("Login".into(), false, window, cx),
                "focus" => self.primary_focus.focus(window, cx),
                "more" => self.more_keys = true,
                "settings" => self.settings_open = true,
                "settings-keys" => self.confirm_key_store(KeyBackend::Keychain, window, cx),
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
        self.flow.running() || banner::is_captured(&self.state.phase) || self.state.phase == Phase::Searching
    }
}

pub fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

const DEMO_CLIP: &str = "operator\tLine 4 / Station 2\nsetpoint=72.5";

impl Render for HidcastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        if self.animating(cx) {
            window.request_animation_frame();
        }
        let p = Palette::get(cx);
        let s = self.state.clone();
        let captured = banner::is_captured(&s.phase);

        let body: AnyElement = if !s.capture.permissions.is_empty() {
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
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(p.surface)
            .text_color(p.text)
            .text_size(px(size::BODY))
            // A 3 px frame round the whole window, reserved in every state:
            // amber while captured, the surface colour otherwise, so the
            // content never moves when it appears.
            .border(px(FRAME))
            .border_color(if captured { theme::amber() } else { p.surface })
            .child(self.header(&s, &p, cx))
            .child(div().id("body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .child(self.footer(&s, &p))
    }
}

// ------------------------------------------------------------------ header ---

impl HidcastView {
    fn header(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let cmd = self.cmd.clone();
        let receivers = s.receivers.clone();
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
                    .child(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(name))
                    .when(s.target.is_some(), |d| d.child(widgets::dot(if linked { theme::green() } else { p.cap_edge }, 7.))),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for r in &receivers {
                    let c = cmd.clone();
                    let id = r.dev_id;
                    let (name, range, layout) = (r.name.clone(), r.in_range, r.layout.name().to_string());
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w(px(200.))
                                .child(div().flex_1().child(name.clone()))
                                .child(div().text_color(pp.muted).text_size(px(size::SMALL)).child(if range {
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
        let identify = Button::new("identify")
            .ghost()
            .icon(Icon::empty().path(assets::ICON_IDENTIFY))
            .tooltip("Identify: blink the receiver's light")
            .accessibility_label("Identify receiver")
            .disabled(!s.link_up)
            .on_click(move |_, _, _| cmd.send(UiCommand::Identify));

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(52.))
            .pl(px(16.))
            .pr(px(12.))
            .when(!s.receivers.is_empty(), |d| d.child(picker))
            .child(div().flex_1())
            .when(s.target.is_some(), |d| {
                d.child(
                    div()
                        .id("signal")
                        .px(px(8.))
                        .py(px(6.))
                        .when(!s.link_up, |d| d.opacity(0.45))
                        .child(widgets::signal_bars(bars, p))
                        .tooltip(move |window, cx| Tooltip::new(sig_tip.clone()).build(window, cx)),
                )
                .child(identify)
            })
            .child(self.settings(s, p, cx))
    }

    fn settings(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let muted = self.muted;
        let caps = s.hotkey_caps.keys.clone();
        let layout = s.layout.name().to_string();
        let target = s.target.clone();
        let ks = s.key_store.clone();
        let pp = *p;
        let view2 = cx.entity().downgrade();
        let target_rows = s.target_dev_id.map(|id| target_settings(&self.cmd, id, s));
        Popover::new("settings")
            .anchor(Anchor::TopRight)
            .default_open(self.settings_open)
            .trigger(Button::new("settings-btn").ghost().icon(IconName::Settings).tooltip("Settings").accessibility_label("Settings"))
            .content(move |_, _, _| {
                let v = view.clone();
                let row = |label: &'static str, right: AnyElement| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.))
                        .min_h(px(32.))
                        .child(div().text_color(pp.text).child(label))
                        .child(right)
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w(px(320.))
                    .p(px(4.))
                    .child(row("Take or return control", keycaps(&caps, CapSize::Small, CapOn::Surface, &pp).into_any_element()))
                    .child(
                        row(
                            "Sounds",
                            Switch::new("sounds")
                                .checked(!muted)
                                .accessibility_label("Play sounds")
                                .on_click(move |on, _, cx| {
                                    let _ = v.update(cx, |this, cx| {
                                        this.muted = !*on;
                                        cx.notify();
                                    });
                                })
                                .into_any_element(),
                        ),
                    )
                    .when_some(target.clone(), |d, t| {
                        d.child(row("Keyboard layout", div().text_color(pp.muted).child(format!("{layout} on {t}")).into_any_element()))
                    })
                    .when_some(target_rows.clone(), |d, rows| d.child(widgets::hairline(&pp)).child(rows.render(&pp)))
                    .child(widgets::hairline(&pp))
                    .child(div().text_color(pp.text).child("Where keys are kept"))
                    .child({
                        let opt = |id: &'static str, label: &'static str, k: KeyBackend| {
                            let v = view2.clone();
                            Radio::new(id)
                                .label(label)
                                .checked(ks.backend == Some(k))
                                .disabled(!ks.switchable || ks.busy)
                                .on_click(move |_, window, cx| {
                                    let _ = v.update(cx, |this, cx| this.confirm_key_store(k, window, cx));
                                })
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(opt("ks-file", "Key file (no password prompts)", KeyBackend::File))
                            .child(opt("ks-keychain", "System keychain", KeyBackend::Keychain))
                            .child(div().text_size(px(size::SMALL)).text_color(pp.muted).child(if ks.busy {
                                "Moving keys…".to_string()
                            } else {
                                ks.detail.clone()
                            }))
                    })
                    .child(widgets::hairline(&pp))
                    .child(
                        div()
                            .text_size(px(size::SMALL))
                            .text_color(pp.muted)
                            .child("Change the shortcut with --hotkey, and the layout with hidcast receivers set-layout."),
                    )
            })
    }
}

// -------------------------------------------------------------------- main ---

impl HidcastView {
    fn main(&mut self, s: &UiState, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.receiver_panel(s, p, window, cx);
        div()
            .flex()
            .flex_col()
            .px(px(24.))
            .pb(px(20.))
            .child(self.hero(s, p))
            .child(self.notices(s, p))
            .child(div().mt(px(20.)).child(widgets::hairline(p)))
            .when_some(panel, |d, panel| d.child(panel).child(widgets::hairline(p)))
            .child(self.send_keys(s, p, cx))
            .child(widgets::hairline(p))
            .child(self.macros(s, p, window, cx))
    }

    /// The hero: route diagram, heading, the detail box (sub-line and the
    /// keys, the command-layer keys, or the auto-release banner), the
    /// primary button and the emergency line. Every slot has a fixed height,
    /// so the hero is [`hero::H`] tall in every state and nothing below it
    /// moves when the state changes.
    fn hero(&self, s: &UiState, p: &Palette) -> impl IntoElement {
        let captured = banner::is_captured(&s.phase);
        let mode = match s.phase {
            _ if copy::local_is_target(s) => RouteMode::Local,
            Phase::Captured | Phase::CommandLayer => RouteMode::Captured,
            Phase::Released | Phase::AutoReleased { .. } if s.link_up => RouteMode::Released,
            _ => RouteMode::Searching,
        };
        let r = Route {
            mode,
            flow: self.flow.value(self.reduced_motion),
            t: self.started.elapsed().as_secs_f32(),
            reduced_motion: self.reduced_motion,
            link_ok: s.link_up,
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
        let heading = div()
            .flex_none()
            .h(px(hero::HEADING))
            .mt(px(hero::HEADING_GAP))
            .text_size(px(size::TITLE))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(px(hero::HEADING))
            .truncate()
            .child(copy::input_location(s));

        // The one primary action.
        let cmd = self.cmd.clone();
        let can_take = s.capture.running && s.link_up && !captured && s.control_blocked.is_none();
        let label = if captured { copy::RETURN_CONTROL } else { copy::TAKE_CONTROL };
        let disabled_why = if captured || can_take {
            None
        } else if s.control_blocked.is_some() {
            Some("Plug the receiver into the computer you want to control.")
        } else if !s.capture.running {
            Some("Input capture is off on this computer.")
        } else {
            Some("Not connected to the receiver yet.")
        };
        let btn = Button::new("primary")
            .track_focus(&self.primary_focus)
            .primary()
            .large()
            .label(label)
            .min_w(px(160.))
            .disabled(!(captured || can_take))
            .when_some(disabled_why, |b, why| b.tooltip(why))
            .on_click(move |_, _, _| cmd.send(if captured { UiCommand::Release } else { UiCommand::Capture }));
        let button_slot = div().flex().flex_none().items_center().h(px(hero::BUTTON)).mt(px(hero::BUTTON_GAP)).child(btn);

        let shift = copy::shift_cap(s.platform);
        let emergency = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(hero::EMERGENCY))
            .mt(px(hero::EMERGENCY_GAP))
            .text_size(px(size::SMALL))
            .text_color(p.muted)
            .child("Emergency: hold")
            .child(div().flex().items_center().gap(px(3.)).child(keycap(shift, CapSize::Small, CapOn::Surface, p)).child("+").child(keycap(shift, CapSize::Small, CapOn::Surface, p)))
            .child("for 3 s");

        div()
            .id("hero")
            .flex()
            .flex_col()
            .flex_none()
            .h(px(hero::H))
            .overflow_hidden()
            .pt(px(hero::TOP))
            .child(route_slot)
            .child(heading)
            .child(self.detail(s, p))
            .child(button_slot)
            .child(emergency)
    }

    /// The hero's fixed-height detail box.
    fn detail(&self, s: &UiState, p: &Palette) -> Div {
        let boxed = div().flex().flex_col().flex_none().h(px(hero::DETAIL)).mt(px(hero::DETAIL_GAP)).overflow_hidden();

        // Auto-released: the banner fills the box; its text wraps inside it.
        if let Phase::AutoReleased { reason, .. } = &s.phase {
            let white = hsla(0., 0., 1., 1.);
            return boxed.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .size_full()
                    .px(px(16.))
                    .rounded(px(8.))
                    .bg(theme::red())
                    .text_color(white)
                    .child(Icon::new(IconName::TriangleAlert).size(px(18.)).flex_none().text_color(white))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).line_clamp(3).child(copy::auto_release_text(reason, s.platform)))
                            .child(div().text_size(px(size::SMALL)).opacity(0.9).line_clamp(1).child(copy::auto_release_hint(s))),
                    ),
            );
        }

        let link_lost = banner::is_captured(&s.phase) && !s.link_up;
        let sub = div()
            .flex_none()
            .h(px(hero::SUB))
            .line_height(px(hero::SUB / 2.))
            .line_clamp(2)
            .text_color(if link_lost { theme::red() } else { p.muted })
            .children(copy::link_line(s));
        // Top-aligned in its slot, so the keycaps sit at the same y in every
        // state; the slack goes above the button.
        let slot = div().flex_none().h(px(hero::KEYS)).mt(px(hero::KEYS_GAP));
        let keys = div().flex().items_center();

        let keys = if s.phase == Phase::CommandLayer {
            // Command layer: one row of keys, each with what it does below.
            keys.items_start().gap(px(22.)).children(copy::command_keys(s).into_iter().map(|(k, what)| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(keycap(k, CapSize::Large, CapOn::Surface, p))
                    .child(div().text_size(px(size::SMALL)).whitespace_nowrap().child(what))
            }))
        } else {
            // Every other state: how to take or return control, in the same slot.
            let mut caps = s.hotkey_caps.keys.clone();
            if caps.is_empty() {
                caps = vec![s.hotkey_short.clone()];
            }
            let captured = s.phase == Phase::Captured;
            let usable = captured || (s.link_up && s.capture.running && s.control_blocked.is_none());
            keys.flex_wrap()
                .gap(px(10.))
                .when(!usable, |d| d.opacity(0.5))
                .child(div().text_color(p.muted).child(format!("{}:", if captured { copy::RETURN_CONTROL } else { copy::TAKE_CONTROL })))
                .child(keycaps(&caps, CapSize::Large, CapOn::Surface, p))
                .when(captured, |d| d.child(div().text_color(p.muted).child("then")).child(keycap("Esc", CapSize::Large, CapOn::Surface, p)))
        };
        boxed.child(sub).child(slot.child(keys))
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
        div().flex().flex_col().gap(px(8.)).when(!lines.is_empty(), |d| d.mt(px(16.))).children(lines.into_iter().enumerate().map(
            move |(i, (text, dismiss))| {
                let c = cmd.clone();
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(div().pt(px(1.)).child(Icon::new(IconName::CircleAlert).size(px(15.)).text_color(theme::red())))
                    .child(div().flex_1().text_color(p.text).child(text))
                    .when(dismiss, |d| {
                        d.child(
                            Button::new(("dismiss", i))
                                .ghost()
                                .xsmall()
                                .label("Dismiss")
                                .on_click(move |_, _, _| c.send(UiCommand::ClearError)),
                        )
                    })
            },
        ))
    }

    fn soft_button(&self, id: impl Into<ElementId>, k: &SoftKeyEntry, enabled: bool) -> Button {
        let cmd = self.cmd.clone();
        let keys = k.chord.clone();
        Button::new(id)
            .outline()
            .small()
            .label(k.label.clone())
            .disabled(!enabled)
            .when(!k.hint.is_empty(), |b| b.tooltip(k.hint.clone()))
            .on_click(move |_, _, _| cmd.send(UiCommand::SendSoftKey(keys.clone())))
    }

    fn send_keys(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let on = s.link_up;
        let os = s.effective_os;
        let soft = soft_keys(os);
        let primary: Vec<&SoftKeyEntry> = soft.iter().filter(|k| k.primary).collect();
        let mut col = div()
            .flex()
            .flex_col()
            .py(px(20.))
            .child(widgets::heading("Send keys", p))
            .child(div().mt(px(2.)).text_size(px(size::SMALL)).text_color(p.muted).child(copy::soft_keys_note(s)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .mt(px(12.))
                    .children(primary.iter().map(|k| self.soft_button(SharedString::from(format!("sk-{}", k.label)), k, on))),
            );
        let open = self.more_keys;
        col = col.child(
            div().flex().mt(px(10.)).ml(px(-8.)).child(
                Button::new("more-keys")
                    .ghost()
                    .small()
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
                // Not again what the primary row already sends (BIOS F2 / F10…).
                let keys: Vec<&SoftKeyEntry> = soft
                    .iter()
                    .filter(|k| k.group == g && !k.primary && !primary.iter().any(|pk| pk.chord == k.chord))
                    .collect();
                if keys.is_empty() {
                    continue;
                }
                let first_group = soft.first().is_some_and(|k| k.group == g);
                let title = if first_group { format!("More {} keys", g.to_lowercase()) } else { g.clone() };
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .mt(px(14.))
                        .child(div().text_size(px(size::SMALL)).text_color(p.muted).child(title))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(keys.into_iter().map(|k| {
                            self.soft_button(SharedString::from(format!("sk-{}-{}", k.group, k.label)), k, on)
                        }))),
                );
            }
        }
        col
    }

    fn macros(&mut self, s: &UiState, p: &Palette, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "this receiver".into());
        let busy = s.macro_progress.is_some();
        let mut col = div().flex().flex_col().pt(px(20.)).child(widgets::heading("Macros", p));
        if s.macros.is_empty() {
            col = col.child(
                div()
                    .mt(px(6.))
                    .text_color(p.muted)
                    .child(format!("No macros for {target}. Add them to macros.toml in the config folder.")),
            );
        }
        let mut list = div().flex().flex_col().mt(px(8.));
        for (i, m) in s.macros.iter().enumerate() {
            if i > 0 {
                list = list.child(div().h(px(1.)).bg(p.hairline));
            }
            list = list.child(self.macro_row(i, m, s, p, cx));
        }
        col = col.child(list);

        let view = cx.entity().downgrade();
        col.child(
            div().mt(px(14.)).flex().items_center().gap(px(12.)).child(
                Button::new("type-clipboard")
                    .outline()
                    .small()
                    .label("Type clipboard…")
                    .disabled(!s.link_up || busy)
                    .tooltip("Type this computer's clipboard text on the target, as keystrokes")
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| this.open_clipboard(None, window, cx));
                    }),
            ),
        )
    }

    fn macro_row(&self, i: usize, m: &MacroView, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let running = s.macro_progress.as_ref().filter(|pr| pr.name == m.name);
        let busy = s.macro_progress.is_some();
        let compact = s.hotkey_caps.compact();
        let mut row = div()
            .id(("macro", i))
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(44.))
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
                .child(Button::new(("cancel", i)).outline().small().label("Cancel").on_click(move |_, _, _| cmd.send(UiCommand::CancelMacro)));
        } else {
            let tip = match &m.problem {
                Some(pr) => format!("Can't run on this target: {pr}"),
                None => m.description.join("\n"),
            };
            let ok = s.link_up && !busy && m.problem.is_none();
            let name = m.name.clone();
            let confirm = m.needs_confirm;
            let view = cx.entity().downgrade();
            let cmd = self.cmd.clone();
            row = row.child(
                Button::new(("run", i))
                    .outline()
                    .small()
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
                        .child(Button::new("confirm-cancel").label("Cancel").on_click(move |_, window, cx| {
                            d1.set(true);
                            if from_controller {
                                c1.send(UiCommand::DismissConfirm);
                            }
                            let _ = v1.update(cx, |this, _| this.confirming = None);
                            window.close_dialog(cx);
                        }))
                        .child(Button::new("confirm-run").primary().label("Run").on_click(move |_, window, cx| {
                            d2.set(true);
                            c2.send(UiCommand::RunMacro(n1.clone()));
                            let _ = v2.update(cx, |this, _| this.confirming = None);
                            window.close_dialog(cx);
                        })),
                )
        });
    }

    /// "Type clipboard…": preview, layout, character count. `text` = canned (shots).
    fn open_clipboard(&mut self, text: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.or_else(|| cx.read_from_clipboard().and_then(|i| i.text()));
        let s = &self.state;
        let layout = s.layout;
        let target = s.target.as_deref().map(copy::target_phrase).unwrap_or_else(|| "the target".into());
        let (text, error) = match text {
            Some(t) if !t.is_empty() => {
                let err = layout.strokes(&t).err().map(|e| {
                    format!("Can't type this with the {} layout: {e}. Nothing will be sent.", layout.name())
                });
                (t, err)
            }
            _ => (String::new(), Some("The clipboard has no text. Copy some text, then try again.".to_string())),
        };
        let n = text.chars().count();
        let mut preview: String = text.chars().take(PREVIEW_CHARS).collect();
        if n > PREVIEW_CHARS {
            preview.push('…');
        }
        let preview = preview.replace('\t', "⇥ ").replace('\n', "⏎\n");
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let t = text.clone();
            let ok = error.is_none() && n > 0;
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child(format!("Type clipboard on {target}")))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .when(n > 0, |d| {
                            d.child(
                                div()
                                    .id("clip-preview")
                                    .max_h(px(160.))
                                    .overflow_y_scroll()
                                    .p(px(12.))
                                    .rounded(px(8.))
                                    .bg(p.surface)
                                    .border_1()
                                    .border_color(p.hairline)
                                    .font_family(mono_font())
                                    .text_size(px(size::SMALL))
                                    .child(preview.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_color(p.muted)
                                .font_features(theme::tabular())
                                .child(format!("{n} characters, typed with the {} layout.", layout.name())),
                        )
                        .when_some(error.clone(), |d, e| {
                            d.child(
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(8.))
                                    .child(Icon::new(IconName::CircleAlert).size(px(15.)).text_color(theme::red()))
                                    .child(div().flex_1().child(e)),
                            )
                        }),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("clip-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("clip-type").primary().label(format!("Type on {target}")).disabled(!ok).on_click(move |_, window, cx| {
                            c.send(UiCommand::TypeClipboard(t.clone()));
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

impl HidcastView {
    /// "Move your keys to the system keychain?"
    fn confirm_key_store(&mut self, to: KeyBackend, window: &mut Window, cx: &mut Context<Self>) {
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
                        .child(Button::new("ks-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("ks-go").primary().label("Move keys").on_click(move |_, window, cx| {
                            c.send(UiCommand::SetKeyStore(to));
                            window.close_dialog(cx);
                        })),
                )
        });
    }
}

fn mono_font() -> SharedString {
    if cfg!(target_os = "macos") {
        "Menlo".into()
    } else if cfg!(windows) {
        "Consolas".into()
    } else {
        "DejaVu Sans Mono".into()
    }
}

// ------------------------------------------------------------ other screens ---

const PREFS_LISTEN: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";
const PREFS_AX: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

impl HidcastView {
    fn permissions(&self, s: &UiState, p: &Palette, _cx: &mut Context<Self>) -> impl IntoElement {
        let mac = s.platform == KeyPlatform::Mac;
        // (title, body, optional (button label, settings URL))
        type Step = (String, String, Option<(&'static str, &'static str)>);
        let mut steps: Vec<Step> = Vec::new();
        let who = "Switch on HIDCast, or the terminal app you started it from.";
        if s.capture.permissions.contains(&PermissionProblem::InputMonitoring) {
            steps.push(("Allow Input Monitoring".into(), who.into(), Some(("Open Input Monitoring settings", PREFS_LISTEN))));
        }
        if s.capture.permissions.contains(&PermissionProblem::Accessibility) {
            steps.push(("Allow Accessibility".into(), who.into(), Some(("Open Accessibility settings", PREFS_AX))));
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
                        .when_some(action, |d, (label, url)| {
                            d.child(div().flex().mt(px(8.)).child(
                                Button::new(SharedString::from(label)).outline().small().label(label).on_click(move |_, _, cx| cx.open_url(url)),
                            ))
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
                        "If HIDCast still can't see the keyboard, quit and reopen it. macOS applies some changes only after a restart."
                    } else {
                        "If it still fails, quit and reopen HIDCast."
                    }))
                    .child(div().flex().mt(px(8.)).child(
                        Button::new("recheck").primary().label("Check again").on_click(move |_, _, _| cmd.send(UiCommand::RecheckPermissions)),
                    )),
            ),
        );
        div()
            .flex()
            .flex_col()
            .px(px(28.))
            .pt(px(20.))
            .pb(px(24.))
            .child(div().text_size(px(size::TITLE)).font_weight(FontWeight::SEMIBOLD).line_height(relative(1.2)).child("Allow HIDCast to use the keyboard and mouse"))
            .child(div().mt(px(6.)).text_color(p.muted).child(format!(
                "To send your keyboard and mouse to a receiver, HIDCast needs these permissions. Until then, they stay with {host}."
            )))
            .child(list)
    }

    fn empty(&self, s: &UiState, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let host = copy::host(s.platform);
        let view = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .items_center()
            .px(px(40.))
            .pt(px(72.))
            .pb(px(24.))
            .child(img(assets::mark(p.dark)).size(px(56.)))
            .child(div().mt(px(20.)).text_size(px(size::TITLE)).font_weight(FontWeight::SEMIBOLD).child("No receivers yet"))
            .child(
                div()
                    .mt(px(8.))
                    .max_w(px(360.))
                    .text_center()
                    .text_color(p.muted)
                    .child(format!("A receiver is the HIDCast USB dongle. Plug it into {host} to set it up here, then plug it into the computer you want to control.")),
            )
            .child(div().flex().mt(px(24.)).child(Button::new("setup").primary().large().label("Set up a receiver").on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.open_setup(window, cx));
            })))
    }

    fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = Palette::get(cx);
        let cmd = self.cmd.clone();
        let host = copy::host(self.state.platform);
        window.open_dialog(cx, move |dialog, _, _| {
            let c = cmd.clone();
            let step = |n: &'static str, body: AnyElement| {
                div()
                    .flex()
                    .gap(px(12.))
                    .child(div().w(px(16.)).flex_none().text_color(p.muted).font_features(theme::tabular()).child(n))
                    .child(div().flex_1().child(body))
            };
            dialog
                .w(px(440.))
                .bg(p.raised)
                .title(div().text_size(px(size::HEADING)).font_weight(FontWeight::SEMIBOLD).child("Set up a receiver"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(step("1", div().child(format!("Plug the receiver into a USB port on {host}.")).into_any_element()))
                        .child(step(
                            "2",
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child("In a terminal, run:")
                                .child(
                                    div()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(px(6.))
                                        .bg(p.surface)
                                        .border_1()
                                        .border_color(p.hairline)
                                        .font_family(mono_font())
                                        .child("hidcast flash"),
                                )
                                .into_any_element(),
                        ))
                        .child(step("3", div().child("Move it to the computer you want to control. It appears here.").into_any_element())),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(Button::new("copy-cmd").label("Copy command").on_click(|_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string("hidcast flash".into()))
                        }))
                        .child(Button::new("setup-done").primary().label("Search again").on_click(move |_, window, cx| {
                            c.send(UiCommand::Rescan);
                            window.close_dialog(cx);
                        })),
                )
        });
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
            .when_some(copy::swap_hint(s), |d, h| {
                d.child(
                    div()
                        .id("swap-hint")
                        .child(h)
                        .tooltip(|window, cx| Tooltip::new("Only for what you type while in control. Change it in settings.").build(window, cx)),
                )
            })
            .when(s.target.is_some(), |d| d.child(div().child(s.layout.name().to_string())))
            .child(div().font_features(theme::tabular()).child(format!("HIDCast {}", env!("CARGO_PKG_VERSION"))))
    }
}

// ------------------------------------------------------- target settings ---

/// "Target computer" and "Swap ⌘ and Ctrl" for one receiver: the settings
/// popover and the local receiver panel. Owned data, so it can move into
/// the popover's content closure.
#[derive(Clone)]
pub struct TargetSettings {
    cmd: Cmd,
    dev_id: u64,
    os_override: Option<TargetOs>,
    /// The line under the OS choices.
    os_note: String,
    swap: SwapSetting,
    swap_title: &'static str,
    swap_note: String,
}

pub fn target_settings(cmd: &Cmd, dev_id: u64, s: &UiState) -> TargetSettings {
    TargetSettings {
        cmd: cmd.clone(),
        dev_id,
        os_override: s.os_override,
        os_note: copy::os_choice_note(s.os_override, s.target_os),
        swap: s.swap_setting,
        swap_title: copy::swap_title(s.platform),
        swap_note: copy::swap_note(s),
    }
}

impl TargetSettings {
    /// A receiver plugged in here (the local panel): only its stored
    /// settings mean anything, since what it detects now is this computer.
    pub fn stored(cmd: &Cmd, dev_id: u64, os_override: Option<TargetOs>, swap: SwapSetting, platform: KeyPlatform) -> Self {
        let note = match swap {
            SwapSetting::Auto if platform == KeyPlatform::Mac => "Automatic: on when it controls a Windows or Linux PC.".to_string(),
            SwapSetting::Auto => "Automatic: on only when a Mac controls a PC.".to_string(),
            SwapSetting::On => "On.".to_string(),
            SwapSetting::Off => "Off.".to_string(),
        };
        TargetSettings {
            cmd: cmd.clone(),
            dev_id,
            os_override,
            os_note: match os_override {
                None => "Detected from USB once it is plugged into the target.".into(),
                Some(o) => format!("Always {}.", copy::os_choice(Some(o))),
            },
            swap,
            swap_title: copy::swap_title(platform),
            swap_note: note,
        }
    }

    pub fn render(&self, p: &Palette) -> Div {
        let note = |t: String| div().text_size(px(size::SMALL)).text_color(p.muted).child(t);
        let (cmd, id) = (self.cmd.clone(), self.dev_id);
        let os = ButtonGroup::new(("target-os", id))
            .outline()
            .small()
            .children(OVERRIDE_CHOICES.iter().enumerate().map(|(i, o)| {
                Button::new(("os", i)).label(copy::os_choice(*o)).selected(self.os_override == *o)
            }))
            .on_click(move |ix: &Vec<usize>, _, _| {
                if let Some(&i) = ix.first() {
                    cmd.send(UiCommand::SetTargetOs { dev_id: id, os: OVERRIDE_CHOICES[i] });
                }
            });
        let cmd = self.cmd.clone();
        let swap = ButtonGroup::new(("swap", id))
            .outline()
            .small()
            .children(SwapSetting::ALL.iter().enumerate().map(|(i, v)| {
                Button::new(("swap", i)).label(copy::swap_choice(*v)).selected(self.swap == *v)
            }))
            .on_click(move |ix: &Vec<usize>, _, _| {
                if let Some(&i) = ix.first() {
                    cmd.send(UiCommand::SetSwap { dev_id: id, swap: SwapSetting::ALL[i] });
                }
            });
        let label = |t: &'static str| div().text_color(p.text).child(t);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label("Target computer"))
            .child(div().flex().child(os))
            .child(note(self.os_note.clone()))
            .child(div().h(px(4.)))
            .child(label(self.swap_title))
            .child(div().flex().child(swap))
            .child(note(self.swap_note.clone()))
    }
}
