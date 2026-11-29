//! The few things GPUI doesn't expose, isolated here.
//!
//! - Overlay click-through. GPUI's `WindowKind::PopUp` already gives a
//!   non-activating, always-on-top window (macOS: a non-activating NSPanel at
//!   pop-up level on every Space; Windows: WS_EX_TOOLWINDOW|WS_EX_TOPMOST).
//!   macOS adds `ignoresMouseEvents`. Windows adds WS_EX_NOACTIVATE only:
//!   WS_EX_TRANSPARENT needs WS_EX_LAYERED, which can blank a
//!   DirectComposition window, and the overlay must never disappear. While
//!   captured the host pointer belongs to the target anyway.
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
