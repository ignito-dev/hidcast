//! Windows only, diagnostic: what does a touchpad scroll look like to us?
//!
//! ```text
//! cargo run -p hidcast-capture --example wheel_probe -- [--seconds 60]
//! ```
//!
//! Grabs nothing: it only watches. For every mouse-wheel event the
//! low-level mouse hook sees it prints the delta, whether Windows marks it
//! injected, and the window under the pointer. Once a second it also prints
//! how many raw reports the precision touchpad sent (Raw Input, usage page
//! 0x0D / usage 0x05). Scroll with the mouse wheel and with two fingers on
//! the touchpad, over the HIDCast window and over other apps, and compare.

#[cfg(not(windows))]
fn main() {
    eprintln!("wheel_probe is Windows only");
}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetAncestor, GetClassNameW, GetMessageW,
        GetWindowTextW, RegisterClassW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT,
        HC_ACTION, HWND_MESSAGE, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_TIMER, WNDCLASSW,
    };

    static START: OnceLock<Instant> = OnceLock::new();
    static TOUCHPAD_REPORTS: AtomicU32 = AtomicU32::new(0);

    fn secs() -> f32 {
        START.get().map(|s| s.elapsed().as_secs_f32()).unwrap_or(0.)
    }

    /// Class and title of the top-level window under `pt`.
    fn window_under(pt: POINT) -> String {
        unsafe {
            let top = GetAncestor(WindowFromPoint(pt), GA_ROOT);
            let mut class = [0u16; 128];
            let n = GetClassNameW(top, &mut class).max(0) as usize;
            let mut title = [0u16; 128];
            let t = GetWindowTextW(top, &mut title).max(0) as usize;
            format!("{} \"{}\"", String::from_utf16_lossy(&class[..n]), String::from_utf16_lossy(&title[..t]))
        }
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let msg = wparam.0 as u32;
        if code == HC_ACTION as i32 && (msg == WM_MOUSEWHEEL || msg == WM_MOUSEHWHEEL) {
            let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let delta = (ms.mouseData >> 16) as u16 as i16;
            println!(
                "{:7.2}s hook   {} {:>5}  injected={} lower_il={} extra={:#x}  over {}",
                secs(),
                if msg == WM_MOUSEWHEEL { "wheel " } else { "hwheel" },
                delta,
                ms.flags & LLMHF_INJECTED != 0,
                ms.flags & LLMHF_LOWER_IL_INJECTED != 0,
                ms.dwExtraInfo,
                window_under(ms.pt),
            );
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_INPUT {
            TOUCHPAD_REPORTS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn run() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let seconds = args
            .iter()
            .position(|a| a == "--seconds")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(60u64);
        START.get_or_init(Instant::now);
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None).expect("module handle").into();
            let class = w!("HIDCastWheelProbe");
            let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst, lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("wheel probe"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst),
                None,
            )
            .expect("message-only window");
            let touchpad = RAWINPUTDEVICE { usUsagePage: 0x0D, usUsage: 0x05, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
            let raw_ok = RegisterRawInputDevices(&[touchpad], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok();
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(hinst), 0).expect("mouse hook");
            SetTimer(None, 0, 1000, None);
            println!(
                "Watching for {seconds} s (touchpad Raw Input: {}). Scroll with the wheel and with two fingers, \
                 over HIDCast and over other apps.",
                if raw_ok { "registered" } else { "NOT available" }
            );
            let end = Instant::now() + Duration::from_secs(seconds);
            let mut msg = MSG::default();
            while Instant::now() < end && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_TIMER {
                    let n = TOUCHPAD_REPORTS.swap(0, Ordering::Relaxed);
                    if n > 0 {
                        println!("{:7.2}s raw    touchpad sent {n} reports in the last second", secs());
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        }
        println!("Done.");
    }
}
