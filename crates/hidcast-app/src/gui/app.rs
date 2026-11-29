//! The main window, the captured overlay and the dialogs.

use std::collections::VecDeque;
use std::time::Instant;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Id, LayerId, Layout, Margin, Order, RichText, Stroke, StrokeKind, Vec2,
    ViewportBuilder, ViewportCommand, ViewportId,
};

use super::Source;
use super::audio::{Audio, Cue};
use crate::controller::banner::{self, Rgb, Tone};
use crate::controller::macros::{SoftKeyEntry, soft_key_groups, soft_keys};
use crate::controller::{Notice, PermissionProblem, Phase, UiCommand, UiState, leds_text};

const OVERLAY_W: f32 = 760.0;
const OVERLAY_H: f32 = 40.0;
const PREVIEW_CHARS: usize = 80;

fn c32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

/// "Type clipboard" dialog contents.
struct ClipDialog {
    text: String,
    error: Option<String>,
}

pub struct HidcastApp {
    source: Source,
    audio: Option<Audio>,
    muted: bool,
    prev_phase: Option<Phase>,
    title: String,
    soft: Vec<SoftKeyEntry>,
    groups: Vec<String>,
    confirm: Option<String>,
    clip: Option<ClipDialog>,
    log: VecDeque<Notice>,
    notices: Option<tokio::sync::mpsc::UnboundedReceiver<Notice>>,
    quit_at: Option<Instant>,
    /// Smoke test: (directory, tag, sent) for self-screenshots.
    shot: Option<(std::path::PathBuf, String, bool)>,
    started: Instant,
}

impl HidcastApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        source: Source,
        quit_at: Option<Instant>,
        shot: Option<(std::path::PathBuf, String)>,
    ) -> Self {
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        cc.egui_ctx.set_global_style(style);
        add_symbol_font(&cc.egui_ctx);
        let notices = match &source {
            Source::Live(h) => h.take_notices(),
            Source::Demo(_) => None,
        };
        let demo = matches!(source, Source::Demo(_));
        Self {
            source,
            // No sound device in the smoke test.
            audio: if demo { None } else { Some(Audio::new()) },
            muted: false,
            prev_phase: None,
            title: String::new(),
            soft: soft_keys(),
            groups: soft_key_groups(),
            confirm: None,
            clip: None,
            log: VecDeque::new(),
            notices,
            quit_at,
            shot: shot.map(|(d, t)| (d, t, false)),
            started: Instant::now(),
        }
    }

    fn state(&self) -> UiState {
        match &self.source {
            Source::Live(h) => h.state(),
            Source::Demo(s) => (**s).clone(),
        }
    }

    fn send(&self, c: UiCommand) {
        if let Source::Live(h) = &self.source {
            h.send(c);
        }
    }

    fn cue(&self, c: Cue) {
        if !self.muted
            && let Some(a) = &self.audio
        {
            a.play(c);
        }
    }

    /// Sounds on phase transitions (runs even while the window is hidden).
    fn transitions(&mut self, s: &UiState) {
        let was = self.prev_phase.replace(s.phase.clone());
        let Some(was) = was else { return };
        let (a, b) = (banner::is_captured(&was), banner::is_captured(&s.phase));
        if !a && b {
            self.cue(Cue::Capture);
        } else if a && !b {
            self.cue(if matches!(s.phase, Phase::AutoReleased { .. }) { Cue::Warning } else { Cue::Release });
        } else if !matches!(was, Phase::AutoReleased { .. }) && matches!(s.phase, Phase::AutoReleased { .. }) {
            self.cue(Cue::Warning);
        }
    }
}

impl eframe::App for HidcastApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(rx) = self.notices.as_mut() {
            while let Ok(n) = rx.try_recv() {
                self.log.push_back(n);
                if self.log.len() > 200 {
                    self.log.pop_front();
                }
            }
        }
        let s = self.state();
        self.transitions(&s);
        let title = banner::window_title(&s);
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        if banner::is_captured(&s.phase) {
            // Keep the overlay alive even if this window is minimised.
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
        if matches!(s.phase, Phase::AutoReleased { .. }) || s.scanning || s.macro_progress.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(t) = self.quit_at {
            if Instant::now() >= t {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(t - Instant::now());
            }
        }
        if s.stopped {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if let Some((dir, tag, sent)) = &mut self.shot
            && !*sent
            && self.started.elapsed() > std::time::Duration::from_millis(1200)
        {
            *sent = true;
            let mut ids = vec![(ViewportId::ROOT, "main")];
            if banner::is_captured(&s.phase) {
                ids.push((overlay_id(), "overlay"));
            }
            for (id, what) in ids {
                let p = dir.join(format!("{what}-{tag}.png"));
                ctx.send_viewport_cmd_to(
                    id,
                    ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| super::shot::save(&p, &img))),
                );
            }
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let s = self.state();
        let ctx = ui.ctx().clone();

        egui::Panel::top("banner").frame(egui::Frame::NONE).show(ui, |ui| banner_ui(ui, &s));
        egui::Panel::bottom("footer").show(ui, |ui| self.footer(ui, &s));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.main_panel(ui, &s));
        });

        if banner::is_captured(&s.phase) {
            // Orange border round the whole window while captured.
            let rect = ctx.content_rect();
            ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("captured-border"))).rect_stroke(
                rect,
                CornerRadius::ZERO,
                Stroke::new(6.0, c32(Tone::Captured.colours().0)),
                StrokeKind::Inside,
            );
            overlay(&ctx, &s);
        }
        self.dialogs(&ctx, &s);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent so the overlay viewport has no background; the main
        // window's panels paint their own.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Closing the window quits: release everything, disconnect.
        if let Source::Live(h) = &mut self.source {
            h.shutdown();
        }
    }
}

/// The bundled fonts lack ⌥ ⇧ ⌘ ⌃ ⌫; add an OS symbol font as a fallback.
fn add_symbol_font(ctx: &egui::Context) {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["/System/Library/Fonts/Apple Symbols.ttf", "/System/Library/Fonts/Supplemental/Arial Unicode.ttf"]
    } else if cfg!(windows) {
        &["C:\\Windows\\Fonts\\seguisym.ttf"]
    } else {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        ]
    };
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else { return };
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    ctx.add_font(FontInsert {
        name: "os-symbols".into(),
        data: egui::FontData::from_owned(bytes),
        families: [egui::FontFamily::Proportional, egui::FontFamily::Monospace]
            .into_iter()
            .map(|family| InsertFontFamily { family, priority: FontPriority::Lowest })
            .collect(),
    });
}

// ------------------------------------------------------------------ banner ---

fn banner_ui(ui: &mut egui::Ui, s: &UiState) {
    let b = banner::banner(s);
    let (bg, fg) = b.tone.colours();
    let (bg, fg) = (c32(bg), c32(fg));
    egui::Frame::NONE.fill(bg).inner_margin(Margin::symmetric(20, 16)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(&b.headline).size(28.0).strong().color(fg));
        ui.add_space(2.0);
        ui.label(RichText::new(&b.body).size(17.0).color(fg));
        if !b.keys.is_empty() {
            ui.add_space(4.0);
            egui::Grid::new("cmd-keys").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                for (k, what) in &b.keys {
                    ui.label(RichText::new(k).size(17.0).strong().monospace().color(fg));
                    ui.label(RichText::new(what).size(16.0).color(fg));
                    ui.end_row();
                }
            });
        }
        if !b.emergency.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(&b.emergency).size(13.0).color(fg.gamma_multiply(0.85)));
        }
    });
}

fn overlay_id() -> ViewportId {
    ViewportId::from_hash_of("hidcast-overlay")
}

/// Always-on-top, click-through strip at the top centre of the screen.
fn overlay(ctx: &egui::Context, s: &UiState) {
    let Some(text) = banner::overlay_text(s) else { return };
    let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(Vec2::new(1440.0, 900.0));
    let x = ((monitor.x - OVERLAY_W) / 2.0).max(0.0);
    let top = if cfg!(target_os = "macos") { 34.0 } else { 6.0 };
    let tone = if s.phase == Phase::CommandLayer { Tone::Command } else { Tone::Captured };
    let builder = ViewportBuilder::default()
        .with_title("HIDCast: input captured")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_mouse_passthrough(true)
        .with_active(false)
        .with_taskbar(false)
        .with_resizable(false)
        .with_has_shadow(false)
        .with_inner_size([OVERLAY_W, OVERLAY_H])
        .with_position([x, top]);
    ctx.show_viewport_immediate(overlay_id(), builder, move |ui, _class| {
        let rect = ui.max_rect();
        let (bg, fg) = tone.colours();
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(10), c32(bg).gamma_multiply(0.94));
        p.text(rect.center(), egui::Align2::CENTER_CENTER, &text, egui::FontId::proportional(16.0), c32(fg));
    });
}

// -------------------------------------------------------------- main panel ---

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).size(15.0).strong());
}

fn led(ui: &mut egui::Ui, name: &str, on: Option<bool>) {
    let (fill, txt) = match on {
        Some(true) => (Color32::from_rgb(70, 190, 90), Color32::BLACK),
        Some(false) => (ui.visuals().faint_bg_color, ui.visuals().weak_text_color()),
        None => (ui.visuals().faint_bg_color, ui.visuals().weak_text_color()),
    };
    egui::Frame::NONE.fill(fill).corner_radius(4).inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
        ui.label(RichText::new(name).color(txt).small().strong());
    });
}

impl HidcastApp {
    fn main_panel(&mut self, ui: &mut egui::Ui, s: &UiState) {
        if !s.capture.permissions.is_empty() {
            permissions_ui(ui, s, |c| self.send(c));
            ui.separator();
        } else if let Some(e) = &s.capture.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Input capture is off: {e}"));
        }
        if s.capture.secure_input {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Secure Event Input is on (a password field or a terminal setting): keys won't be captured.",
            );
        }

        // Receiver row.
        section(ui, "Receiver");
        ui.horizontal_wrapped(|ui| {
            let current = s.target.clone().unwrap_or_else(|| "choose…".into());
            egui::ComboBox::from_id_salt("receiver").selected_text(current).width(220.0).show_ui(ui, |ui| {
                for r in &s.receivers {
                    let range = match (r.in_range, r.rssi) {
                        (true, Some(v)) => format!("  ● in range ({v} dBm)"),
                        (true, None) => "  ● in range".into(),
                        (false, _) => String::new(),
                    };
                    let label = format!("{}  [{}]{range}", r.name, r.layout.name());
                    if ui.selectable_label(r.selected, label).clicked() {
                        self.send(UiCommand::SelectReceiver(r.dev_id));
                    }
                }
                if s.receivers.is_empty() {
                    ui.label("No receivers. Provision one with `hidcast flash`.");
                }
            });
            if ui.add_enabled(!s.scanning, egui::Button::new("Rescan")).clicked() {
                self.send(UiCommand::Rescan);
            }
            if s.scanning {
                ui.spinner();
            }
            if ui.add_enabled(s.link_up, egui::Button::new("Identify")).on_hover_text("Blink the receiver's LED").clicked() {
                self.send(UiCommand::Identify);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let link = if s.link_up {
                "Link: connected".to_string()
            } else if s.target.is_some() {
                match &s.link_detail {
                    Some(d) => format!("Link: down ({d})"),
                    None => "Link: connecting…".into(),
                }
            } else {
                "Link: —".into()
            };
            ui.label(link);
            if let Some(r) = s.rssi {
                ui.label(format!("· signal {r} dBm (last scan)"));
            }
            ui.label(format!("· layout {}", s.layout.name()));
        });
        ui.horizontal(|ui| {
            use hidcast_proto::hid::led as l;
            ui.label("Target LEDs:");
            let bit = |b: u8| s.leds.map(|v| v & b != 0);
            led(ui, "Caps", bit(l::CAPS_LOCK));
            led(ui, "Num", bit(l::NUM_LOCK));
            led(ui, "Scroll", bit(l::SCROLL_LOCK));
            if let Some(u) = s.usb {
                let mut v = Vec::new();
                if !u.usb_configured {
                    v.push("USB not configured");
                }
                if u.usb_suspended {
                    v.push("target asleep (USB suspended)");
                }
                if u.boot_protocol {
                    v.push("boot protocol (BIOS)");
                }
                if !v.is_empty() {
                    ui.label(RichText::new(v.join(" · ")).color(ui.visuals().warn_fg_color));
                }
            }
            if let Some(v) = s.leds {
                ui.label(RichText::new(leds_text(v)).weak().small());
            }
        });
        if !s.others_in_range.is_empty() {
            ui.label(RichText::new(format!("Other receivers nearby: {}", s.others_in_range.join(", "))).weak());
        }

        // The big button.
        ui.add_space(8.0);
        let target = s.target.clone().unwrap_or_else(|| "target".into());
        let captured = banner::is_captured(&s.phase);
        let can_capture = s.capture.running && s.link_up && !captured;
        let (label, fill) = if captured {
            ("Release (back to this computer)".to_string(), c32(Tone::Released.colours().0))
        } else {
            (format!("Control {target}"), c32(Tone::Captured.colours().0))
        };
        let btn = egui::Button::new(RichText::new(label).size(20.0).strong().color(Color32::WHITE))
            .fill(fill)
            .min_size(Vec2::new(ui.available_width().min(460.0), 48.0));
        let r = ui.add_enabled(captured || can_capture, btn);
        let r = if captured || can_capture {
            r.on_hover_text(format!("Same as {}", s.hotkey_text))
        } else if !s.capture.running {
            r.on_disabled_hover_text("Input capture isn't available (see permissions above)")
        } else {
            r.on_disabled_hover_text("Not connected to the receiver")
        };
        if r.clicked() {
            self.send(if captured { UiCommand::Release } else { UiCommand::Capture });
        }
        ui.label(RichText::new(format!("Hotkey: {} · emergency: {}", s.hotkey_text, s.emergency_text)).weak());

        // Soft keys.
        section(ui, "Soft keys");
        ui.label(RichText::new("Send a key combination to the target without capturing (for keys this computer keeps for itself).").weak());
        for g in &self.groups {
            let g = g.as_str();
            let open = g == "System";
            egui::CollapsingHeader::new(g).default_open(open).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for k in self.soft.iter().filter(|k| k.group == g) {
                        if ui.add_enabled(s.link_up, egui::Button::new(&k.label)).clicked() {
                            self.send(UiCommand::SendSoftKey(k.chord.clone()));
                        }
                    }
                });
            });
        }

        // Macros + clipboard.
        section(ui, &format!("Macros for {target}"));
        if let Some(p) = &s.macro_progress {
            ui.horizontal(|ui| {
                let f = if p.total == 0 { 0.0 } else { p.done as f32 / p.total as f32 };
                ui.add(egui::ProgressBar::new(f).desired_width(300.0).text(format!("{} {}/{}", p.name, p.done, p.total)));
                if ui.button("Cancel").clicked() {
                    self.send(UiCommand::CancelMacro);
                }
            });
        }
        if s.macros.is_empty() {
            ui.label(RichText::new("No macros configured for this target.").weak());
        }
        let busy = s.macro_progress.is_some();
        egui::Grid::new("macros").num_columns(3).striped(true).show(ui, |ui| {
            for m in &s.macros {
                let slot = m.slot.map(|n| format!("cmd {n}")).unwrap_or_default();
                ui.label(&m.name).on_hover_text(m.description.join("\n"));
                ui.label(RichText::new(slot).weak());
                let hover = match &m.problem {
                    Some(p) => format!("Can't run on this target: {p}"),
                    None => m.description.join("\n"),
                };
                let ok = s.link_up && !busy && m.problem.is_none();
                if ui.add_enabled(ok, egui::Button::new("Run")).on_hover_text(&hover).on_disabled_hover_text(&hover).clicked() {
                    if m.needs_confirm {
                        self.confirm = Some(m.name.clone());
                    } else {
                        self.send(UiCommand::RunMacro(m.name.clone()));
                    }
                }
                ui.end_row();
            }
        });
        ui.add_space(4.0);
        if ui
            .add_enabled(s.link_up && !busy, egui::Button::new("Type clipboard…"))
            .on_hover_text("Type this computer's clipboard text on the target as keystrokes")
            .clicked()
        {
            let text = arboard::Clipboard::new().and_then(|mut c| c.get_text());
            self.clip = Some(match text {
                Ok(t) => {
                    let error = s.layout.strokes(&t).err().map(|e| {
                        format!("Can't type this on a {} keyboard: {e}. Nothing will be sent.", s.layout.name())
                    });
                    ClipDialog { text: t, error }
                }
                Err(e) => ClipDialog { text: String::new(), error: Some(format!("No text on the clipboard ({e}).")) },
            });
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui, s: &UiState) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.muted, "Mute sounds");
            ui.separator();
            ui.label(RichText::new(format!("capture: {}", if s.capture.running { s.capture.backend.as_str() } else { "off" })).weak());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("Closing this window quits HIDCast and releases everything.").weak().small());
            });
        });
        if let Some(e) = &s.last_error {
            ui.horizontal(|ui| {
                ui.colored_label(ui.visuals().error_fg_color, e);
                if ui.small_button("Dismiss").clicked() {
                    self.send(UiCommand::ClearError);
                }
            });
        }
        egui::CollapsingHeader::new("Activity").default_open(false).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(140.0).stick_to_bottom(true).show(ui, |ui| {
                for n in &self.log {
                    if n.warn {
                        ui.colored_label(ui.visuals().warn_fg_color, &n.text);
                    } else {
                        ui.label(RichText::new(&n.text).monospace().small());
                    }
                }
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context, s: &UiState) {
        // A command-layer macro asked for confirmation.
        if self.confirm.is_none()
            && let Some(n) = &s.confirm_request
        {
            self.confirm = Some(n.clone());
        }
        if let Some(name) = self.confirm.clone() {
            let desc = s.macros.iter().find(|m| m.name == name).map(|m| m.description.clone()).unwrap_or_default();
            let mut open = true;
            let mut decided = None;
            egui::Window::new(format!("Run “{name}”?"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(format!("This sends to {}:", s.target.as_deref().unwrap_or("the target")));
                    for d in &desc {
                        ui.label(RichText::new(format!("  {d}")).monospace());
                    }
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Run").strong()).clicked() {
                            decided = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            decided = Some(false);
                        }
                    });
                });
            if !open {
                decided = Some(false);
            }
            if let Some(run) = decided {
                if run {
                    self.send(UiCommand::RunMacro(name));
                } else {
                    self.send(UiCommand::DismissConfirm);
                }
                self.confirm = None;
            }
        }

        if let Some(clip) = &self.clip {
            let mut open = true;
            let mut send = false;
            let mut close = false;
            egui::Window::new("Type clipboard")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    let n = clip.text.chars().count();
                    let preview: String = clip.text.chars().take(PREVIEW_CHARS).collect();
                    let preview = preview.replace('\n', "⏎").replace('\t', "⇥");
                    ui.label(format!("{n} character(s) on the clipboard:"));
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(RichText::new(format!("{preview}{}", if n > PREVIEW_CHARS { "…" } else { "" })).monospace());
                    });
                    ui.label(format!("Target layout: {}.", s.layout.name()));
                    if let Some(e) = &clip.error {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    ui.horizontal(|ui| {
                        let ok = clip.error.is_none() && n > 0;
                        if ui.add_enabled(ok, egui::Button::new(RichText::new("Type it on the target").strong())).clicked() {
                            send = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            if send {
                self.send(UiCommand::TypeClipboard(clip.text.clone()));
            }
            if send || close || !open {
                self.clip = None;
            }
        }
    }
}

// ------------------------------------------------------------- permissions ---

const PREFS_LISTEN: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";
const PREFS_AX: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = url;
}

fn permissions_ui(ui: &mut egui::Ui, s: &UiState, mut send: impl FnMut(UiCommand)) {
    egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("HIDCast needs permission to capture your keyboard and mouse").size(18.0).strong());
        ui.label("Until then, capture is off: the hotkey and the Control button do nothing. Soft keys still work.");
        let mac = s.capture.permissions.iter().any(|p| matches!(p, PermissionProblem::InputMonitoring | PermissionProblem::Accessibility));
        if mac {
            let who = "this app (or the terminal you started it from, e.g. Terminal or iTerm)";
            ui.label("1. Open System Settings → Privacy & Security.");
            let mut step = 2;
            if s.capture.permissions.contains(&PermissionProblem::InputMonitoring) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{step}. Under Input Monitoring, switch on {who}."));
                    if ui.button("Open Input Monitoring").clicked() {
                        open_url(PREFS_LISTEN);
                    }
                });
                step += 1;
            }
            if s.capture.permissions.contains(&PermissionProblem::Accessibility) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{step}. Under Accessibility, switch on {who}."));
                    if ui.button("Open Accessibility").clicked() {
                        open_url(PREFS_AX);
                    }
                });
                step += 1;
            }
            ui.label(format!("{step}. Click Re-check. If it still fails, quit HIDCast and start it again (macOS applies some grants only on restart)."));
        }
        for p in &s.capture.permissions {
            if let PermissionProblem::Other(t) = p {
                ui.label(t);
            }
        }
        if ui.button(RichText::new("Re-check").strong()).clicked() {
            send(UiCommand::RecheckPermissions);
        }
    });
}
