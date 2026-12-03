//! Windows backend: `WH_KEYBOARD_LL` + `WH_MOUSE_LL` on a dedicated thread
//! with a message loop. Returning 1 from a hook swallows the event. Mouse
//! deltas come from Raw Input (`RIDEV_INPUTSINK` on a message-only window)
//! when available, otherwise from LL-hook point differences.
//!
//! A precision touchpad's two-finger scroll never reaches the hooks: while
//! control is taken it comes from the touchpad's own Raw Input reports
//! instead, and Windows' own touchpad scrolling is off (see
//! [`super::windows_touchpad`]).
//!
//! Limits: Ctrl+Alt+Del, Win+L, UAC/secure desktop and windows of elevated
//! processes (when we're not elevated) are never seen. Windows silently
//! unhooks LL hooks whose callbacks are slow, so callbacks only call the sink.

use std::cell::RefCell;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use hidcast_proto::hid::button;
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC_EX};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RID_INPUT, RIM_TYPEHID, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW,
    RegisterClassW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_INPUT, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSW,
};

use super::windows_touchpad::{self as touchpad, Touchpads};
use crate::keymap::{win_ll_code, win_media_vk_to_hid, OsKey, WIN_ALTGR_FAKE_LCTRL};
use crate::{CaptureBackend, CaptureError, EventSink, RawEvent, Result, Verdict};

const MOUSE_MOVE_ABSOLUTE: u16 = 0x01;

struct HookState {
    sink: Arc<dyn EventSink>,
    raw_input: bool,
    last_pt: Option<POINT>,
    touchpads: Touchpads,
}

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

fn sink() -> Option<Arc<dyn EventSink>> {
    STATE.with(|s| s.borrow().as_ref().map(|s| s.sink.clone()))
}

fn swallow_ret(v: Verdict, code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match v {
        Verdict::Swallow => LRESULT(1),
        Verdict::Pass => unsafe { CallNextHookEx(None, code, wparam, lparam) },
    }
}

/// LL-hook scancode → our `OsKey::Win` code (`0xE0xx` for extended keys).
fn win_code(scan: u32, extended: bool, vk: u32) -> OsKey {
    if scan == WIN_ALTGR_FAKE_LCTRL as u32 {
        return OsKey::Win(WIN_ALTGR_FAKE_LCTRL);
    }
    let mut sc = scan & 0xFF;
    let mut ext = extended;
    if sc == 0 {
        if let Some(h) = win_media_vk_to_hid(vk) {
            return OsKey::Hid(h);
        }
        let mapped = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
        sc = mapped & 0xFF;
        ext = mapped & 0xFF00 == 0xE000;
    }
    OsKey::Win(win_ll_code(sc as u8, ext))
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let Some(sink) = sink() else {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    };
    if kb.flags.0 & LLKHF_INJECTED.0 != 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let msg = wparam.0 as u32;
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let key = win_code(kb.scanCode, kb.flags.0 & LLKHF_EXTENDED.0 != 0, kb.vkCode);
    // LL hooks don't flag autorepeat; the router detects repeats itself.
    let v = sink.on_event(RawEvent::Key { code: key, down, repeat: false });
    swallow_ret(v, code, wparam, lparam)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if ms.flags & LLMHF_INJECTED != 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let Some(sink) = sink() else {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    };
    let hi = (ms.mouseData >> 16) as u16;
    let btn = |b: u8, down: bool| RawEvent::MouseButton { button: b, down };
    let ev = match wparam.0 as u32 {
        WM_MOUSEMOVE => {
            let (raw, last) = STATE.with(|s| {
                let s = s.borrow();
                s.as_ref().map(|s| (s.raw_input, s.last_pt)).unwrap_or((false, None))
            });
            if raw {
                // Deltas come via WM_INPUT; here we only decide pass/swallow.
                let v = if sink.wants_grab() { Verdict::Swallow } else { Verdict::Pass };
                return swallow_ret(v, code, wparam, lparam);
            }
            let (dx, dy) = last.map(|p| (ms.pt.x - p.x, ms.pt.y - p.y)).unwrap_or((0, 0));
            let v = sink.on_event(RawEvent::MouseMove { dx, dy });
            if v == Verdict::Pass || last.is_none() {
                // Cursor moved (or first sample): track its real position.
                STATE.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        s.last_pt = Some(ms.pt);
                    }
                });
            }
            return swallow_ret(v, code, wparam, lparam);
        }
        WM_LBUTTONDOWN => btn(button::LEFT, true),
        WM_LBUTTONUP => btn(button::LEFT, false),
        WM_RBUTTONDOWN => btn(button::RIGHT, true),
        WM_RBUTTONUP => btn(button::RIGHT, false),
        WM_MBUTTONDOWN => btn(button::MIDDLE, true),
        WM_MBUTTONUP => btn(button::MIDDLE, false),
        m @ (WM_XBUTTONDOWN | WM_XBUTTONUP) => {
            let b = match hi {
                1 => button::BACK,
                2 => button::FORWARD,
                _ => return unsafe { CallNextHookEx(None, code, wparam, lparam) },
            };
            btn(b, m == WM_XBUTTONDOWN)
        }
        WM_MOUSEWHEEL => RawEvent::Scroll { v120: hi as i16 as i32, h120: 0 },
        WM_MOUSEHWHEEL => RawEvent::Scroll { v120: 0, h120: hi as i16 as i32 },
        _ => return unsafe { CallNextHookEx(None, code, wparam, lparam) },
    };
    swallow_ret(sink.on_event(ev), code, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        raw_input(HRAWINPUT(lparam.0 as _));
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// One `WM_INPUT`: mouse motion, or a touchpad report.
fn raw_input(h: HRAWINPUT) {
    let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    unsafe { GetRawInputData(h, RID_INPUT, None, &mut size, header) };
    if size < header {
        return;
    }
    // u64s: RAWINPUT needs 8-byte alignment.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let n = unsafe { GetRawInputData(h, RID_INPUT, Some(buf.as_mut_ptr().cast()), &mut size, header) };
    if n == u32::MAX || n < header {
        return;
    }
    let Some(sink) = sink() else { return };
    let raw = buf.as_ptr() as *const RAWINPUT;
    let kind = unsafe { (*raw).header.dwType };
    if kind == RIM_TYPEMOUSE.0 {
        let m = unsafe { (*raw).data.mouse };
        if m.usFlags.0 & MOUSE_MOVE_ABSOLUTE == 0 && (m.lLastX != 0 || m.lLastY != 0) {
            sink.on_event(RawEvent::MouseMove { dx: m.lLastX, dy: m.lLastY });
        }
    } else if kind == RIM_TYPEHID.0 {
        let grabbed = sink.wants_grab();
        let device = unsafe { (*raw).header.hDevice };
        // RAWHID: dwSizeHid, dwCount, then dwCount reports of dwSizeHid bytes.
        let bytes: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), n as usize) };
        let hid = &mut bytes[header as usize..];
        if hid.len() < 8 {
            return;
        }
        let each = u32::from_ne_bytes([hid[0], hid[1], hid[2], hid[3]]) as usize;
        let count = u32::from_ne_bytes([hid[4], hid[5], hid[6], hid[7]]) as usize;
        let (v, h) = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(t) = s.as_mut().map(|s| &mut s.touchpads) else { return (0, 0) };
            if !grabbed {
                t.reset();
                return (0, 0);
            }
            t.input(device, each, count, &mut hid[8..])
        });
        if v != 0 || h != 0 {
            sink.on_event(RawEvent::Scroll { v120: v, h120: h });
        }
    }
}

pub struct WinBackend {
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
}

impl WinBackend {
    pub fn new() -> Self {
        Self { thread: None, thread_id: 0 }
    }
}

impl Default for WinBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for WinBackend {
    fn name(&self) -> &'static str {
        "windows-llhook"
    }

    fn start(&mut self, sink: Arc<dyn EventSink>) -> Result<()> {
        if self.thread.is_some() {
            return Err(CaptureError::AlreadyStarted);
        }
        touchpad::restore_leftover();
        let (tx, rx) = mpsc::channel::<Result<u32>>();
        let t = std::thread::Builder::new()
            .name("hidcast-llhook".into())
            .spawn(move || run_hooks(sink, tx))
            .map_err(|e| CaptureError::Os(e.to_string()))?;
        match rx.recv() {
            Ok(Ok(id)) => {
                self.thread_id = id;
                self.thread = Some(t);
                Ok(())
            }
            Ok(Err(e)) => {
                let _ = t.join();
                Err(e)
            }
            Err(_) => {
                let _ = t.join();
                Err(CaptureError::Os("hook thread exited".into()))
            }
        }
    }

    /// Swallowing in the hooks is the whole grab on Windows, except for the
    /// touchpad's own gestures, which never reach the hooks.
    fn set_grab(&mut self, grab: bool) -> Result<()> {
        if grab {
            touchpad::suppress_local();
        } else {
            touchpad::restore_local();
        }
        Ok(())
    }

    fn stop(&mut self) {
        touchpad::restore_local();
        if let Some(t) = self.thread.take() {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = t.join();
        }
    }
}

impl Drop for WinBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_hooks(sink: Arc<dyn EventSink>, ready: mpsc::Sender<Result<u32>>) {
    unsafe {
        let hinst: HINSTANCE = match GetModuleHandleW(None) {
            Ok(h) => h.into(),
            Err(e) => {
                let _ = ready.send(Err(CaptureError::Os(e.to_string())));
                return;
            }
        };
        // Message-only window for Raw Input.
        let class = w!("HIDCastRawInputSink");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("hidcast"),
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
        .ok();
        let raw_input = hwnd.is_some_and(|hwnd| {
            let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
            RegisterRawInputDevices(&[dev], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok()
        });
        if !raw_input {
            log::warn!("Raw Input unavailable; using LL-hook mouse deltas");
        }
        // The precision touchpad, for its scroll gestures (see windows_touchpad).
        let touchpad_input = hwnd.is_some_and(|hwnd| {
            let dev = RAWINPUTDEVICE { usUsagePage: 0x0D, usUsage: 0x05, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
            RegisterRawInputDevices(&[dev], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok()
        });
        if !touchpad_input {
            log::warn!("touchpad Raw Input unavailable; touchpad scrolling stays local");
        }
        STATE.with(|s| {
            *s.borrow_mut() =
                Some(HookState { sink: sink.clone(), raw_input, last_pt: None, touchpads: Touchpads::default() })
        });

        let hooks: std::result::Result<(HHOOK, HHOOK), _> = (|| {
            let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(hinst), 0)?;
            match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(hinst), 0) {
                Ok(ms) => Ok((kb, ms)),
                Err(e) => {
                    let _ = UnhookWindowsHookEx(kb);
                    Err(e)
                }
            }
        })();
        let (kb, ms) = match hooks {
            Ok(h) => h,
            Err(e) => {
                STATE.with(|s| *s.borrow_mut() = None);
                if let Some(h) = hwnd {
                    let _ = DestroyWindow(h);
                }
                let _ = ready.send(Err(CaptureError::Os(format!("SetWindowsHookExW failed: {e}"))));
                return;
            }
        };
        let _ = ready.send(Ok(GetCurrentThreadId()));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }

        let _ = UnhookWindowsHookEx(kb);
        let _ = UnhookWindowsHookEx(ms);
        if let Some(h) = hwnd {
            let _ = DestroyWindow(h);
        }
        STATE.with(|s| *s.borrow_mut() = None);
    }
    sink.on_capture_lost();
}
