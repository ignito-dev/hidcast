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
pub const PHASES: &[&str] =
    &["released", "captured", "command", "auto", "searching", "permissions", "empty", "macro", "clipboard", "confirm", "focus", "more", "settings"];

#[cfg(feature = "gui-shots")]
pub fn render_all(dir: &Path, hotkey: &hidcast_capture::HotkeyConfig) -> anyhow::Result<()> {
    use std::sync::Arc;

    use gpui_kit::*;

    use super::app::{Cmd, HidcastView, Mode};
    use super::overlay::{self, OverlayView};
    use super::theme;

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
    let shoot = |cx: &mut HeadlessAppContext, win: AnyWindowHandle, name: String| -> anyhow::Result<()> {
        for _ in 0..3 {
            cx.run_until_parked();
            let _ = cx.update_window(win, |_, window, _| window.refresh());
        }
        cx.run_until_parked();
        let img = cx.capture_screenshot(win)?;
        save(&dir.join(name), img.width(), img.height(), img.as_raw());
        let _ = cx.update_window(win, |_, window, _| window.remove_window());
        cx.run_until_parked();
        Ok(())
    };
    for dark in [false, true] {
        cx.update(|cx| theme::apply(dark, cx));
        let tag = if dark { "dark" } else { "light" };
        for phase in PHASES {
            let state = super::demo_state(phase, hotkey);
            let dialog = match *phase {
                "clipboard" => Some("clipboard"),
                "confirm" => Some("confirm"),
                "focus" => Some("focus"),
                "more" => Some("more"),
                "settings" => Some("settings"),
                _ => None,
            };
            let st = state.clone();
            let w = cx.open_window(size(px(520.), px(660.)), move |window, cx| {
                let v = cx.new(|cx| {
                    let mut v = HidcastView::new(Cmd::default(), st, Mode::Shot, window, cx);
                    v.demo_dialog = dialog;
                    v
                });
                cx.new(|cx| gpui_kit::base::Root::new(v, window, cx))
            })?;
            shoot(&mut cx, w.into(), format!("{phase}-{tag}.png"))?;
            if crate::controller::banner::is_captured(&state.phase) {
                let st = state.clone();
                let w = cx.open_window(size(px(overlay::W), px(overlay::H)), move |_, cx| cx.new(|_| OverlayView::canned(st)))?;
                shoot(&mut cx, w.into(), format!("overlay-{phase}-{tag}.png"))?;
            }
        }
    }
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
