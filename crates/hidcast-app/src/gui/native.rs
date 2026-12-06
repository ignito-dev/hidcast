//! The few things GPUI doesn't expose, isolated here.
//!
//! - Overlay click-through. GPUI's `WindowKind::PopUp` already gives a
//!   non-activating, always-on-top window (macOS: a non-activating NSPanel at
//!   pop-up level on every Space; Windows: WS_EX_TOOLWINDOW|WS_EX_TOPMOST).
//!   macOS adds `ignoresMouseEvents`. Windows adds WS_EX_NOACTIVATE only:
//!   WS_EX_TRANSPARENT needs WS_EX_LAYERED, which can blank a
//!   DirectComposition window, and the overlay must never disappear. While
//!   captured the host pointer belongs to the target anyway.
//! - The overlay window's own look ([`bare`]). GPUI builds a window without
//!   a title bar as a titled one with full-size content, so the system draws
//!   a frame for it (rounded, with a shadow; glassy on macOS 26 and later)
//!   behind the pill. macOS: the window is made borderless, without a shadow.
//!   Windows: no border, no rounded corners and no shadow from the DWM.
//! - How round the system makes a window's corners ([`window_corner_radius`]),
//!   so the frame drawn round the window while in control follows them
//!   instead of being cut off.
//! - The Dock icon when run outside an .app bundle (`cargo run`).

use gpui_kit::Window;

#[cfg(not(any(target_os = "macos", windows)))]
pub fn click_through(_window: &Window) {}

/// Make the overlay window ignore the mouse (best effort).
#[cfg(any(target_os = "macos", windows))]
pub fn click_through(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    match handle.as_raw() {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => {
            // SAFETY: GPUI hands out its live content NSView; we're on the main thread.
            let view: &objc2_app_kit::NSView = unsafe { h.ns_view.cast().as_ref() };
            if let Some(w) = view.window() {
                w.setIgnoresMouseEvents(true);
            }
        }
        #[cfg(windows)]
        RawWindowHandle::Win32(h) => {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_NOACTIVATE};
            let hwnd = HWND(h.hwnd.get() as *mut _);
            // SAFETY: a live top-level window owned by this thread.
            unsafe {
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
            }
        }
        _ => {}
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn bare(_window: &Window) -> Box<dyn FnOnce()> {
    Box::new(|| {})
}

/// Leave nothing of the overlay window on screen but what HIDCast draws in
/// it (best effort). Returns the change, to be made once GPUI is no longer
/// in the middle of opening the window: the system answers it with a resize
/// that GPUI can't take while it is.
#[cfg(any(target_os = "macos", windows))]
pub fn bare(window: &Window) -> Box<dyn FnOnce()> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return Box::new(|| {}) };
    match handle.as_raw() {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(h) => {
            use objc2_app_kit::NSWindowStyleMask;
            // SAFETY: GPUI hands out its live content NSView; we're on the main thread.
            let view: &objc2_app_kit::NSView = unsafe { h.ns_view.cast().as_ref() };
            let Some(w) = view.window() else { return Box::new(|| {}) };
            Box::new(move || {
                // Still a non-activating panel: it must never take the focus.
                w.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
                w.setHasShadow(false);
            })
        }
        #[cfg(windows)]
        RawWindowHandle::Win32(h) => {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Dwm::{
                DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
            };
            let hwnd = h.hwnd.get();
            /// `DWMWA_COLOR_NONE`: no border at all.
            const NO_BORDER: u32 = 0xFFFF_FFFE;
            Box::new(move || {
                let hwnd = HWND(hwnd as *mut _);
                let set = |attr, value: u32| {
                    // SAFETY: the overlay window, which lives as long as the
                    // app; `value` outlives the call and is the 4 bytes each
                    // of these attributes takes. An attribute this Windows
                    // doesn't know fails, which is fine.
                    let _ = unsafe { DwmSetWindowAttribute(hwnd, attr, &value as *const u32 as *const _, 4) };
                };
                set(DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED.0 as u32);
                set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32);
                set(DWMWA_BORDER_COLOR, NO_BORDER);
            })
        }
        _ => Box::new(|| {}),
    }
}

/// The radius (pt) the system rounds a window's bottom corners with: what
/// is drawn right into a corner is cut off along it. 0: square corners.
pub fn window_corner_radius() -> f32 {
    #[cfg(target_os = "macos")]
    {
        // macOS 26 made windows rounder (16 pt for one without a toolbar).
        if objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= 26 { 16. } else { 10. }
    }
    // Windows 11. Windows 10 has square corners: the frame's inner corners
    // are then rounder than they need to be, which shows as nothing more
    // than a slightly thicker corner.
    #[cfg(windows)]
    {
        8.
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        0.
    }
}

#[cfg(target_os = "macos")]
const ICON_PNG: &[u8] = include_bytes!("../../../../assets/icon/png/hidcast-512.png");

/// macOS: the Dock icon (an .app bundle has HIDCast.icns already; this
/// covers `cargo run` and the bare binary). Windows uses the embedded
/// resource (build.rs); Linux the .desktop file.
pub fn set_app_icon() {
    #[cfg(target_os = "macos")]
    {
        use objc2::AllocAnyThread;
        use objc2_app_kit::{NSApplication, NSImage};
        use objc2_foundation::{MainThreadMarker, NSData};
        let Some(mtm) = MainThreadMarker::new() else { return };
        let data = NSData::with_bytes(ICON_PNG);
        if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
            // SAFETY: main thread (checked above).
            unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&img)) };
        }
    }
}
