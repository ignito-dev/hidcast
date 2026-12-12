//! Development aid: `--gui-shots DIR` (feature `gui-shots`) renders every
//! canned state, light and dark, to PNG with GPUI's headless renderer. No
//! window is ever shown, and no screen-recording permission is needed.
//! Minimal uncompressed PNG writer below.

#![cfg_attr(not(feature = "gui-shots"), allow(dead_code))]

use std::path::Path;

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// RGBA8 `pixels` (row-major) → PNG bytes.
pub fn png(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks(width * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    // zlib, stored (uncompressed) deflate blocks.
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(if i + 1 == blocks.len() { 1 } else { 0 });
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

pub fn save(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    match std::fs::write(path, png(width as usize, height as usize, rgba)) {
        Ok(()) => eprintln!("screenshot: {}", path.display()),
        Err(e) => eprintln!("screenshot {}: {e}", path.display()),
    }
}

/// Canned states rendered by `--gui-shots`.
pub const PHASES: &[&str] = &[
    "released",
    "captured",
    "pending",
    "locked",
    "command",
    "auto",
    "searching",
    "permissions",
    "empty",
    "macro",
    "clipboard",
    "confirm",
    "focus",
    "more",
    "settings",
    "help",
    "auto-limit",
    "auto-os",
    "auto-forced",
    "auto-locked",
    "auto-pending",
    "auto-watchdog",
    "long-name",
    "long-name-auto",
    "searching-long",
    "searching-refused",
    "key-failed",
    "key-unconfirmed",
    "job-unconfirmed",
    "target-asleep",
    "usb-new",
    "usb-new-dfu",
    "usb-known",
    "usb-known-update",
    "usb-unknown",
    "usb-unknown-button",
    "usb-boot-other",
    "usb-boot-known",
    "usb-adopted",
    "usb-flashing",
    "usb-done",
    "usb-crash",
    "usb-dev-firmware",
    "settings-keys",
    "keys-save",
    "keys-load",
    "settings-backup",
    "released-windows",
    "released-mac",
    "released-bios",
    "settings-target",
    "receivers",
    "pair-qr",
    "usb-pair",
    "usb-pair-connected",
    "hotkey-record",
    "macro-editor",
    "macro-step-edit",
    "send-keys-recent",
    "type-text",
    "type-text-long",
    "type-text-sending",
];

/// States that change only the hero: their "Send keys" heading must sit at
/// the same y (verified at the end of [`render_all`]).
pub const HERO_STATES: &[&str] = &[
    "released",
    "captured",
    "pending",
    "locked",
    "command",
    "auto",
    "searching",
    "searching-long",
    "macro",
    "released-windows",
    "released-mac",
    "released-bios",
    "type-text-sending",
    "send-keys-recent",
];

/// Receiver-view states: the header must sit at the same place in each.
pub const USB_STATES: &[&str] = &["usb-known", "usb-known-update", "usb-flashing", "usb-done", "usb-crash", "usb-new", "usb-new-dfu", "usb-unknown", "usb-unknown-button", "usb-boot-other", "usb-boot-known", "usb-adopted"];

/// Receiver-view states: also rendered tall (`<phase>-tall-<tag>.png`) so
/// the whole body shows.
fn also_tall(phase: &str) -> bool {
    phase.starts_with("usb-") || matches!(phase, "send-keys-recent" | "type-text-sending" | "more" | "settings-backup" | "help")
}

/// One render: (name, "Send keys" top or the receiver view's body line, header ink (y, x), scale).
type Geometry = (String, Option<usize>, Option<(usize, usize)>, usize);

/// RGBA image view for the geometry checks.
struct Shot<'a> {
    w: usize,
    h: usize,
    px: &'a [u8],
}

impl Shot<'_> {
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.w + x) * 4;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }
    /// Top of the "Send keys" label: the first inked row in the tool
    /// group's label column below the second full-width hairline under the
    /// header (the first is the group's top edge, above "Type text"; the
    /// second is the line between "Type text" and "Send keys"). `bg` is the
    /// group's own colour. The hero panel's edge and the line above its
    /// legend strip are never the hairline colour, and the route's borders
    /// never span the width, so they can't be mistaken for one.
    fn send_keys_top(&self, bg: [u8; 3], hairline: [u8; 3]) -> Option<usize> {
        let (x0, x1) = (self.w / 10, self.w * 9 / 10);
        let is_line = |y: usize| (x0..x1).all(|x| self.at(x, y) == hairline);
        let first = (self.h / 8..self.h).find(|&y| is_line(y))?;
        let after = (first..self.h).find(|&y| !is_line(y))?;
        let line = (after..self.h).find(|&y| is_line(y))?;
        let (l0, l1) = (self.w / 20, self.w / 5);
        (line + 2..self.h).find(|&y| (l0..l1).any(|x| self.at(x, y) != bg))
    }
    /// First (row, column) of the header's wordmark: of anything there in
    /// the text colour `ink`. Not "anything that isn't the background":
    /// while in control, the light of the hero panel is on the header.
    fn header_ink(&self, ink: [u8; 3]) -> Option<(usize, usize)> {
        let (x1, y1) = (self.w / 2, self.h / 12);
        let y = (0..y1).find(|&y| (0..x1).any(|x| self.at(x, y) == ink))?;
        let x = (0..x1).find(|&x| (0..y1).any(|y| self.at(x, y) == ink))?;
        Some((y, x))
    }
}

/// Phases also rendered at the window's minimum size (`<phase>-min-<tag>.png`).
fn also_min(phase: &str) -> bool {
    phase.starts_with("auto") || phase.starts_with("long-name") || matches!(phase, "released" | "captured" | "command" | "type-text" | "settings")
}

#[cfg(feature = "gui-shots")]
pub fn render_all(dir: &Path, hotkey: &hidcast_capture::HotkeyConfig) -> anyhow::Result<()> {
    use std::sync::Arc;

    use gpui_kit::*;

    use super::app::{Cmd, HidcastView, Mode};
    use super::overlay::{self, OverlayView};
    use super::theme;
    use crate::controller::{Phase, copy};

    std::fs::create_dir_all(dir)?;
    let ts = gpui_kit::platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(ts, Arc::new(super::assets::HidcastAssets), || {
        gpui_kit::platform::current_headless_renderer()
    });
    cx.update(|cx| {
        gpui_kit::init(cx);
        // Final frames, not entrance animations.
        cx.set_reduce_motion(true);
    });
    let shoot = |cx: &mut HeadlessAppContext, win: AnyWindowHandle, name: String| -> anyhow::Result<(usize, usize, Vec<u8>)> {
        for _ in 0..3 {
            cx.run_until_parked();
            let _ = cx.update_window(win, |_, window, _| window.refresh());
        }
        cx.run_until_parked();
        let img = cx.capture_screenshot(win)?;
        save(&dir.join(name), img.width(), img.height(), img.as_raw());
        let _ = cx.update_window(win, |_, window, _| window.remove_window());
        cx.run_until_parked();
        Ok((img.width() as usize, img.height() as usize, img.into_raw()))
    };
    // HIDCAST_SHOTS=released,settings: render only these (quicker checks).
    let only: Option<Vec<String>> = std::env::var("HIDCAST_SHOTS").ok().map(|v| v.split(',').map(|s| s.trim().to_string()).collect());
    let mut problems = Vec::new();
    for dark in [false, true] {
        cx.update(|cx| theme::apply(dark, cx));
        let tag = if dark { "dark" } else { "light" };
        let pal = if dark { theme::Palette::dark() } else { theme::Palette::light() };
        let rgb = |c: Hsla| {
            let c = c.to_rgb();
            [(c.r * 255.).round() as u8, (c.g * 255.).round() as u8, (c.b * 255.).round() as u8]
        };
        let (group, hairline, ink) = (rgb(pal.raised), rgb(pal.hairline), rgb(pal.text));
        // (phase, size) -> "Send keys" top / header ink, physical px.
        let mut tops: Vec<Geometry> = Vec::new();
        // (phase, size) -> the receiver view's header ink position, physical px.
                let mut usb_lines: Vec<(String, Option<(usize, usize)>)> = Vec::new();
        for phase in PHASES {
            if only.as_ref().is_some_and(|o| !o.iter().any(|x| x == phase)) {
                continue;
            }
            let state = super::demo_state(phase, hotkey);
            let dialog = match *phase {
                "clipboard" => Some("clipboard"),
                "confirm" => Some("confirm"),
                "focus" => Some("focus"),
                "more" => Some("more"),
                "settings" | "settings-target" => Some("settings"),
                "help" => Some("help"),
                "hotkey-record" => Some("hotkey-record"),
                "macro-editor" => Some("macro-editor"),
                "macro-step-edit" => Some("macro-step-edit"),
                "type-text" => Some("type-text"),
                "type-text-long" => Some("type-text-long"),
                "settings-keys" => Some("settings-keys"),
                "keys-save" => Some("keys-save"),
                "keys-load" => Some("keys-load"),
                "settings-backup" => Some("settings"),
                "receivers" => Some("receivers"),
                "pair-qr" => Some("pair-qr"),
                "usb-pair" | "usb-pair-connected" => Some("usb-pair"),
                _ => None,
            };
            let sizes: &[(f32, f32, &str)] = if also_min(phase) {
                &[(520., 660., ""), (480., 600., "-min")]
            } else if also_tall(phase) {
                &[(520., 660., ""), (520., 1000., "-tall")]
            } else {
                &[(520., 660., "")]
            };
            for &(w, h, suffix) in sizes {
                let st = state.clone();
                let win = cx.open_window(size(px(w), px(h)), move |window, cx| {
                    let v = cx.new(|cx| {
                        let mut v = HidcastView::new(Cmd::default(), st, Mode::Shot, window, cx);
                        v.demo_dialog = dialog;
                        v
                    });
                    cx.new(|cx| gpui_kit::base::Root::new(v, window, cx))
                })?;
                let img = shoot(&mut cx, win.into(), format!("{phase}{suffix}-{tag}.png"))?;
                if HERO_STATES.contains(phase) {
                    let im = Shot { w: img.0, h: img.1, px: &img.2 };
                    let scale = im.w / w as usize;
                    tops.push((format!("{phase}{suffix}"), im.send_keys_top(group, hairline), im.header_ink(ink), scale));
                }
                if USB_STATES.contains(phase) {
                    let im = Shot { w: img.0, h: img.1, px: &img.2 };
                    usb_lines.push((format!("{phase}{suffix}"), im.header_ink(ink)));
                }
            }
            if crate::controller::banner::is_captured(&state.phase) {
                let st = state.clone();
                let w = cx.open_window(size(px(overlay::W), px(overlay::H)), move |_, cx| cx.new(|_| OverlayView::canned(st, None)))?;
                shoot(&mut cx, w.into(), format!("overlay-{phase}-{tag}.png"))?;
            }
            // The pill's alerts: control returned, and returned on its own.
            let alerts: &[(&str, Phase, bool)] = match *phase {
                "released" => &[("returned", Phase::Captured, true)],
                "auto" => &[("auto", Phase::Captured, false)],
                "searching" => &[("lost", Phase::Released, true)],
                _ => &[],
            };
            for (name, was_phase, was_up) in alerts {
                let mut was = state.clone();
                was.phase = was_phase.clone();
                was.link_up = *was_up;
                let Some(alert) = copy::pill_alert(&copy::AlertView::of(&was), &copy::AlertView::of(&state)) else {
                    anyhow::bail!("no pill alert for {phase}");
                };
                let st = state.clone();
                let width = overlay::alert_width(&alert);
                let w = cx.open_window(size(px(width), px(overlay::H)), move |_, cx| cx.new(|_| OverlayView::canned(st, Some(alert))))?;
                shoot(&mut cx, w.into(), format!("overlay-alert-{name}-{tag}.png"))?;
            }
        }
        // Fixed geometry: per window size, every hero state puts "Send
        // keys" and the header text at the same pixel.
        let size_of = |n: &str| if n.ends_with("-min") { "-min" } else if n.ends_with("-tall") { "-tall" } else { "" };
        for suffix in ["", "-min", "-tall"] {
            let group: Vec<_> = tops.iter().filter(|(n, ..)| size_of(n) == suffix).collect();
            for (name, top, ink, scale) in &group {
                let logical = top.map(|t| format!("{:.1}", t as f32 / *scale as f32)).unwrap_or_else(|| "not found".into());
                eprintln!("geometry {tag}: {name:<14} \"Send keys\" top y = {logical} pt, header ink at {ink:?} px");
            }
            if let Some((first, top0, ink0, _)) = group.first() {
                for (name, top, ink, _) in &group[1..] {
                    if top != top0 || top.is_none() {
                        problems.push(format!("{tag}: \"Send keys\" in {name} at {top:?}, in {first} at {top0:?}"));
                    }
                    if ink != ink0 {
                        problems.push(format!("{tag}: header text in {name} at {ink:?}, in {first} at {ink0:?}"));
                    }
                }
            }
        }
        // The receiver view: the header doesn't move between states (the
        // body below the picture is as tall as what it has to show).
        for suffix in ["", "-tall"] {
            let group: Vec<_> = usb_lines.iter().filter(|(n, _)| n.ends_with("-tall") == (suffix == "-tall")).collect();
            if let Some((first, ink0)) = group.first() {
                for (name, ink) in &group[1..] {
                    if ink != ink0 {
                        problems.push(format!("{tag}: header text in {name} at {ink:?}, in {first} at {ink0:?}"));
                    }
                }
            }
        }
    }
    if !problems.is_empty() {
        anyhow::bail!("the layout moves between states:\n  {}", problems.join("\n  "));
    }
    eprintln!("geometry: OK (hero height {} pt in every state)", super::app::hero::H);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc_and_header() {
        assert_eq!(super::crc32(b"IEND"), 0xAE42_6082);
        let p = super::png(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert!(p.starts_with(b"\x89PNG"));
    }
}
