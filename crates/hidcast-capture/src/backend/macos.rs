//! macOS backend: a `CGEventTap` (session level, active/default option) on
//! its own CFRunLoop thread. Returning NULL from the tap swallows an event.
//! The cursor is frozen while grabbed with
//! `CGAssociateMouseAndMouseCursorPosition(false)`.
//!
//! Needs **Input Monitoring** and **Accessibility** for the responsible app
//! (the terminal when run from one, or the signed .app bundle).

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use hidcast_proto::hid::button;

use crate::keymap::{mac_nx_keytype_to_hid, OsKey};
use crate::{CaptureBackend, CaptureError, EventSink, RawEvent, Result, Verdict};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFRunLoopRef = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CGEventRef = *mut c_void;
type CFDataRef = *const c_void;
type TapCallback = unsafe extern "C" fn(*mut c_void, u32, CGEventRef, *mut c_void) -> CGEventRef;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: CFStringRef;
    static kCFRunLoopDefaultMode: CFStringRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source_handled: u8) -> i32;
    fn CFRunLoopStop(rl: CFRunLoopRef);
    fn CFRunLoopWakeUp(rl: CFRunLoopRef);
    fn CFMachPortCreateRunLoopSource(alloc: CFTypeRef, port: CFMachPortRef, order: isize) -> CFRunLoopSourceRef;
    fn CFMachPortInvalidate(port: CFMachPortRef);
    fn CFRelease(cf: CFTypeRef);
    fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
    fn CFDataGetLength(data: CFDataRef) -> isize;
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFDictionaryCreate(
        alloc: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventCreateData(alloc: CFTypeRef, event: CGEventRef) -> CFDataRef;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

// Minimal Objective-C runtime access for NSEvent (scroll direction only;
// see `system_defined` for why media keys don't go through it). AppKit must
// be loaded for the NSEvent class to exist.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

// CGEventType
const EV_LEFT_DOWN: u32 = 1;
const EV_LEFT_UP: u32 = 2;
const EV_RIGHT_DOWN: u32 = 3;
const EV_RIGHT_UP: u32 = 4;
const EV_MOUSE_MOVED: u32 = 5;
const EV_LEFT_DRAGGED: u32 = 6;
const EV_RIGHT_DRAGGED: u32 = 7;
const EV_KEY_DOWN: u32 = 10;
const EV_KEY_UP: u32 = 11;
const EV_FLAGS_CHANGED: u32 = 12;
const EV_SYSTEM_DEFINED: u32 = 14;
const EV_SCROLL: u32 = 22;
const EV_OTHER_DOWN: u32 = 25;
const EV_OTHER_UP: u32 = 26;
const EV_OTHER_DRAGGED: u32 = 27;
const EV_TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const EV_TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;

// CGEventField
const F_BUTTON_NUMBER: u32 = 3;
const F_DELTA_X: u32 = 4;
const F_DELTA_Y: u32 = 5;
const F_AUTOREPEAT: u32 = 8;
const F_KEYCODE: u32 = 9;
const F_SCROLL_FIXED_1: u32 = 93;
const F_SCROLL_FIXED_2: u32 = 94;

const SESSION_TAP: u32 = 1;
const HEAD_INSERT: u32 = 0;
const OPTION_DEFAULT: u32 = 0;

const fn bit(t: u32) -> u64 {
    1 << t
}
const EVENT_MASK: u64 = bit(EV_LEFT_DOWN)
    | bit(EV_LEFT_UP)
    | bit(EV_RIGHT_DOWN)
    | bit(EV_RIGHT_UP)
    | bit(EV_MOUSE_MOVED)
    | bit(EV_LEFT_DRAGGED)
    | bit(EV_RIGHT_DRAGGED)
    | bit(EV_KEY_DOWN)
    | bit(EV_KEY_UP)
    | bit(EV_FLAGS_CHANGED)
    | bit(EV_SYSTEM_DEFINED)
    | bit(EV_SCROLL)
    | bit(EV_OTHER_DOWN)
    | bit(EV_OTHER_UP)
    | bit(EV_OTHER_DRAGGED);

const KVK_CAPS_LOCK: u16 = 0x39;

/// Device-dependent modifier flag (IOLLEvent.h `NX_DEVICE*KEYMASK`) for a
/// modifier keycode, so left/right are told apart.
fn device_modifier_mask(keycode: u16) -> Option<u64> {
    Some(match keycode {
        0x3B => 0x0000_0001, // LCtrl
        0x38 => 0x0000_0002, // LShift
        0x3C => 0x0000_0004, // RShift
        0x37 => 0x0000_0008, // LCmd
        0x36 => 0x0000_0010, // RCmd
        0x3A => 0x0000_0020, // LOption
        0x3D => 0x0000_0040, // ROption
        0x3E => 0x0000_2000, // RCtrl
        _ => return None,
    })
}

/// Status of the two permissions an active event tap needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacPermissions {
    /// System Settings → Privacy & Security → Input Monitoring.
    pub input_monitoring: bool,
    /// System Settings → Privacy & Security → Accessibility.
    pub accessibility: bool,
}

impl MacPermissions {
    /// HIDCast creates an *active* (input-blocking) event tap, which needs
    /// Accessibility. Accessibility also covers listening to events, so
    /// Input Monitoring is not required on its own.
    pub fn granted(&self) -> bool {
        self.accessibility
    }

    pub fn into_result(self) -> Result<()> {
        if self.granted() {
            return Ok(());
        }
        let missing = ["Accessibility"];
        Err(CaptureError::PermissionDenied(format!(
            "grant {} to this app (or the terminal running it) in System Settings → Privacy & Security, \
             then restart it",
            missing.join(" and ")
        )))
    }
}

/// Check permissions without prompting. Accessibility implies the ability
/// to listen to events, so `input_monitoring` is reported as granted with it.
pub fn check_permissions() -> MacPermissions {
    unsafe {
        let ax = AXIsProcessTrusted() != 0;
        MacPermissions { input_monitoring: ax || CGPreflightListenEventAccess(), accessibility: ax }
    }
}

/// Ask macOS for Accessibility. Shows the system dialog ("HIDCast would like
/// to control this computer…" with an Open System Settings button), which also
/// adds HIDCast to the Accessibility list so the user only flips the switch.
/// System Settings deep links are unreliable across macOS versions; the
/// system dialog always lands on the right page.
pub fn request_permissions() -> MacPermissions {
    unsafe {
        if AXIsProcessTrusted() == 0 {
            let keys = [kAXTrustedCheckOptionPrompt as CFTypeRef];
            let values = [kCFBooleanTrue];
            let dict = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            if !dict.is_null() {
                AXIsProcessTrustedWithOptions(dict);
                CFRelease(dict);
            }
        }
    }
    check_permissions()
}

/// Secure Event Input (password fields, some terminals) hides keystrokes
/// from event taps.
pub fn secure_input_active() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

struct TapCtx {
    sink: Arc<dyn EventSink>,
    port: AtomicPtr<c_void>,
    /// Modifier keycodes we believe are down (for keys without a device mask).
    mods_down: RefCell<HashSet<u16>>,
    /// Sub-unit scroll remainder (v, h) in 1/120 units.
    scroll_frac: RefCell<(f64, f64)>,
}

struct Objc {
    nsevent: *mut c_void,
    sel_event_with_cg: *mut c_void,
    sel_inverted: *mut c_void,
}

impl Objc {
    fn load() -> Option<Self> {
        unsafe {
            let nsevent = objc_getClass(c"NSEvent".as_ptr());
            if nsevent.is_null() {
                return None;
            }
            Some(Self {
                nsevent,
                sel_event_with_cg: sel_registerName(c"eventWithCGEvent:".as_ptr()),
                sel_inverted: sel_registerName(c"isDirectionInvertedFromDevice".as_ptr()),
            })
        }
    }

    /// Run `f` with the NSEvent for `ev` inside an autorelease pool.
    unsafe fn with_nsevent<R>(&self, ev: CGEventRef, f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let send: unsafe extern "C" fn(*mut c_void, *mut c_void, CGEventRef) -> *mut c_void =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let obj = send(self.nsevent, self.sel_event_with_cg, ev);
            let r = if obj.is_null() { None } else { Some(f(obj)) };
            objc_autoreleasePoolPop(pool);
            r
        }
    }

    unsafe fn scroll_inverted(&self, ev: CGEventRef) -> bool {
        unsafe {
            self.with_nsevent(ev, |obj| {
                let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8 =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                f(obj, self.sel_inverted) != 0
            })
            .unwrap_or(false)
        }
    }
}

thread_local! {
    static OBJC: Option<Objc> = Objc::load();
}

/// How a system-defined event keeps its subtype and `data1` in the form
/// `CGEventCreateData` gives. That form is a list of records, each a 4-byte
/// tag (value count as u16, value type, field number) followed by its
/// values, all big endian. The subtype is the one 32-bit integer of field
/// 83, and `data1` is the first 32-bit integer of field 84, which comes
/// right after it.
const TAG_SUBTYPE: [u8; 4] = [0, 1, VALUE_I32, 83];
const VALUE_I32: u8 = 0x40;
const FIELD_DATA: u8 = 84;

/// The serialized form of `ev`.
unsafe fn event_bytes(ev: CGEventRef) -> Option<Vec<u8>> {
    unsafe {
        let data = CGEventCreateData(std::ptr::null(), ev);
        if data.is_null() {
            return None;
        }
        let (ptr, len) = (CFDataGetBytePtr(data), CFDataGetLength(data));
        let bytes = if ptr.is_null() || len <= 0 {
            None
        } else {
            Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
        };
        CFRelease(data);
        bytes
    }
}

/// `(subtype, data1)` from a serialized system-defined event.
///
/// Looks for the two records by their tags, one right after the other,
/// so it doesn't depend on which records come before them (that differs
/// between events) or on knowing every value type.
fn parse_system_defined(bytes: &[u8]) -> Option<(i16, isize)> {
    let int = |b: &[u8]| i32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    bytes.windows(16).find_map(|w| {
        let data_tag = &w[8..12];
        let found = w[..4] == TAG_SUBTYPE
            && u16::from_be_bytes([data_tag[0], data_tag[1]]) >= 1
            && data_tag[2] == VALUE_I32
            && data_tag[3] == FIELD_DATA;
        found.then(|| (int(&w[4..8]) as i16, int(&w[12..16]) as isize))
    })
}

/// What NSEvent calls `subtype` and `data1` of a system-defined event
/// (media keys are subtype 8).
///
/// Read from the event's serialized form, not through
/// `+[NSEvent eventWithCGEvent:]`. For the system-defined event that a Caps
/// Lock press sends, that conversion looks up the keyboard input sources,
/// which macOS only allows on the main thread: on this thread the process
/// is killed (`dispatch_assert_queue`, seen on macOS 27). The serialized
/// form isn't documented; the tests check it against events built by AppKit.
unsafe fn system_defined(ev: CGEventRef) -> Option<(i16, isize)> {
    parse_system_defined(&unsafe { event_bytes(ev) }?)
}

unsafe extern "C" fn tap_callback(_proxy: *mut c_void, ty: u32, ev: CGEventRef, user: *mut c_void) -> CGEventRef {
    let ctx = unsafe { &*(user as *const TapCtx) };
    match catch_unwind(AssertUnwindSafe(|| unsafe { handle(ctx, ty, ev) })) {
        Ok(Verdict::Swallow) => std::ptr::null_mut(),
        _ => ev,
    }
}

unsafe fn handle(ctx: &TapCtx, ty: u32, ev: CGEventRef) -> Verdict {
    let sink = &*ctx.sink;
    let int = |f| unsafe { CGEventGetIntegerValueField(ev, f) };
    match ty {
        EV_TAP_DISABLED_TIMEOUT => {
            log::warn!("event tap disabled by timeout; re-enabling");
            let port = ctx.port.load(Ordering::Acquire);
            if !port.is_null() {
                unsafe { CGEventTapEnable(port, true) };
            }
            sink.on_capture_lost();
            Verdict::Pass
        }
        EV_TAP_DISABLED_USER => {
            log::error!("event tap disabled by user input");
            sink.on_capture_lost();
            Verdict::Pass
        }
        EV_KEY_DOWN | EV_KEY_UP => sink.on_event(RawEvent::Key {
            code: OsKey::Mac(int(F_KEYCODE) as u16),
            down: ty == EV_KEY_DOWN,
            repeat: int(F_AUTOREPEAT) != 0,
        }),
        EV_FLAGS_CHANGED => {
            let kc = int(F_KEYCODE) as u16;
            let code = OsKey::Mac(kc);
            if kc == KVK_CAPS_LOCK {
                // One event per physical press (toggle); synthesise a tap.
                let v = sink.on_event(RawEvent::Key { code, down: true, repeat: false });
                sink.on_event(RawEvent::Key { code, down: false, repeat: false });
                return v;
            }
            let down = match device_modifier_mask(kc) {
                Some(mask) => (unsafe { CGEventGetFlags(ev) } & mask) != 0,
                None => {
                    let mut set = ctx.mods_down.borrow_mut();
                    if set.remove(&kc) { false } else { set.insert(kc) }
                }
            };
            sink.on_event(RawEvent::Key { code, down, repeat: false })
        }
        EV_SYSTEM_DEFINED => {
            let Some((subtype, data1)) = (unsafe { system_defined(ev) }) else {
                return Verdict::Pass;
            };
            if subtype != 8 {
                return Verdict::Pass;
            }
            let nx = ((data1 as u64 & 0xFFFF_0000) >> 16) as u32;
            let flags = data1 as u64 & 0xFFFF;
            let state = (flags & 0xFF00) >> 8;
            let Some(hid) = mac_nx_keytype_to_hid(nx) else {
                return Verdict::Pass;
            };
            let down = match state {
                0x0A => true,
                0x0B => false,
                _ => return Verdict::Pass,
            };
            sink.on_event(RawEvent::Key { code: OsKey::Hid(hid), down, repeat: flags & 1 != 0 })
        }
        EV_MOUSE_MOVED | EV_LEFT_DRAGGED | EV_RIGHT_DRAGGED | EV_OTHER_DRAGGED => {
            sink.on_event(RawEvent::MouseMove { dx: int(F_DELTA_X) as i32, dy: int(F_DELTA_Y) as i32 })
        }
        EV_LEFT_DOWN | EV_LEFT_UP => {
            sink.on_event(RawEvent::MouseButton { button: button::LEFT, down: ty == EV_LEFT_DOWN })
        }
        EV_RIGHT_DOWN | EV_RIGHT_UP => {
            sink.on_event(RawEvent::MouseButton { button: button::RIGHT, down: ty == EV_RIGHT_DOWN })
        }
        EV_OTHER_DOWN | EV_OTHER_UP => {
            let b = match int(F_BUTTON_NUMBER) {
                2 => button::MIDDLE,
                3 => button::BACK,
                4 => button::FORWARD,
                _ => return if sink.wants_grab() { Verdict::Swallow } else { Verdict::Pass },
            };
            sink.on_event(RawEvent::MouseButton { button: b, down: ty == EV_OTHER_DOWN })
        }
        EV_SCROLL => {
            // Fixed-point line deltas (fractional for trackpads); axis 1 > 0
            // = up, axis 2 > 0 = left. Undo "natural scrolling" so the target
            // gets device-native direction and applies its own preference.
            let mut v = unsafe { CGEventGetDoubleValueField(ev, F_SCROLL_FIXED_1) };
            let mut h = -unsafe { CGEventGetDoubleValueField(ev, F_SCROLL_FIXED_2) };
            if OBJC.with(|o| o.as_ref().is_some_and(|o| unsafe { o.scroll_inverted(ev) })) {
                v = -v;
                h = -h;
            }
            let mut frac = ctx.scroll_frac.borrow_mut();
            frac.0 += v * 120.0;
            frac.1 += h * 120.0;
            let (v120, h120) = (frac.0.trunc(), frac.1.trunc());
            frac.0 -= v120;
            frac.1 -= h120;
            drop(frac);
            sink.on_event(RawEvent::Scroll { v120: v120 as i32, h120: h120 as i32 })
        }
        _ => Verdict::Pass,
    }
}

struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}

pub struct MacBackend {
    thread: Option<JoinHandle<()>>,
    run_loop: Option<SendPtr>,
    stop: Arc<AtomicBool>,
    grabbed: bool,
}

impl MacBackend {
    pub fn new() -> Self {
        Self { thread: None, run_loop: None, stop: Arc::new(AtomicBool::new(false)), grabbed: false }
    }
}

impl Default for MacBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for MacBackend {
    fn name(&self) -> &'static str {
        "macos-cgeventtap"
    }

    fn start(&mut self, sink: Arc<dyn EventSink>) -> Result<()> {
        if self.thread.is_some() {
            return Err(CaptureError::AlreadyStarted);
        }
        check_permissions().into_result()?;
        if secure_input_active() {
            log::warn!("Secure Event Input is active: keystrokes will not be visible until it is turned off");
        }
        self.stop.store(false, Ordering::Release);
        let stop = self.stop.clone();
        let (tx, rx) = mpsc::channel::<Result<SendPtr>>();
        let thread = std::thread::Builder::new()
            .name("hidcast-cgeventtap".into())
            .spawn(move || run_tap(sink, stop, tx))
            .map_err(|e| CaptureError::Os(e.to_string()))?;
        match rx.recv() {
            Ok(Ok(rl)) => {
                self.run_loop = Some(rl);
                self.thread = Some(thread);
                Ok(())
            }
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(CaptureError::Os("event tap thread exited".into()))
            }
        }
    }

    fn set_grab(&mut self, grab: bool) -> Result<()> {
        if grab == self.grabbed {
            return Ok(());
        }
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(if grab { 0 } else { 1 });
            if grab {
                CGDisplayHideCursor(CGMainDisplayID());
            } else {
                CGDisplayShowCursor(CGMainDisplayID());
            }
        }
        self.grabbed = grab;
        Ok(())
    }

    fn stop(&mut self) {
        let _ = self.set_grab(false);
        self.stop.store(true, Ordering::Release);
        if let Some(rl) = self.run_loop.take() {
            unsafe {
                CFRunLoopStop(rl.0);
                CFRunLoopWakeUp(rl.0);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MacBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_tap(sink: Arc<dyn EventSink>, stop: Arc<AtomicBool>, ready: mpsc::Sender<Result<SendPtr>>) {
    let ctx = Box::into_raw(Box::new(TapCtx {
        sink: sink.clone(),
        port: AtomicPtr::new(std::ptr::null_mut()),
        mods_down: RefCell::new(HashSet::new()),
        scroll_frac: RefCell::new((0.0, 0.0)),
    }));
    unsafe {
        let port = CGEventTapCreate(SESSION_TAP, HEAD_INSERT, OPTION_DEFAULT, EVENT_MASK, tap_callback, ctx as *mut c_void);
        if port.is_null() {
            drop(Box::from_raw(ctx));
            let _ = ready.send(Err(CaptureError::PermissionDenied(
                "CGEventTapCreate failed: grant Input Monitoring and Accessibility in System Settings → \
                 Privacy & Security to this app (or the terminal running it)"
                    .into(),
            )));
            return;
        }
        (*ctx).port.store(port, Ordering::Release);
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
        let rl = CFRunLoopGetCurrent();
        CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);
        let _ = ready.send(Ok(SendPtr(rl)));
        while !stop.load(Ordering::Acquire) {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, 0);
        }
        CGEventTapEnable(port, false);
        CFMachPortInvalidate(port);
        CFRelease(source);
        CFRelease(port);
        drop(Box::from_raw(ctx));
    }
    // Whatever happens, don't leave the router thinking it owns input.
    sink.on_capture_lost();
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only handed to AppKit, never read here.
    #[allow(dead_code)]
    #[repr(C)]
    struct NsPoint {
        x: f64,
        y: f64,
    }

    /// Run `f` with a system-defined CGEvent that AppKit built from
    /// `subtype` and `data1`. `false` if AppKit made none.
    unsafe fn with_system_defined_event(subtype: i16, data1: isize, f: impl FnOnce(CGEventRef)) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let make: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                usize,
                NsPoint,
                usize,
                f64,
                isize,
                *mut c_void,
                i16,
                isize,
                isize,
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let sel = sel_registerName(
                c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:".as_ptr(),
            );
            let class = objc_getClass(c"NSEvent".as_ptr());
            let event = if class.is_null() {
                std::ptr::null_mut()
            } else {
                make(
                    class,
                    sel,
                    EV_SYSTEM_DEFINED as usize,
                    NsPoint { x: 0.0, y: 0.0 },
                    0,
                    0.0,
                    0,
                    std::ptr::null_mut(),
                    subtype,
                    data1,
                    -1,
                )
            };
            let cg = if event.is_null() {
                std::ptr::null_mut()
            } else {
                let get: unsafe extern "C" fn(*mut c_void, *mut c_void) -> CGEventRef =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                get(event, sel_registerName(c"CGEvent".as_ptr()))
            };
            let made = !cg.is_null();
            if made {
                f(cg);
            }
            objc_autoreleasePoolPop(pool);
            made
        }
    }

    #[test]
    fn parses_the_serialized_fields() {
        // The end of an event as macOS 26 serialized it: fields 106 and 107,
        // then the subtype (8) and the data (play, key down; data2 = -1).
        let tail: &[u8] = &[
            0, 1, 0x40, 0x6a, 0, 0, 0, 0, //
            0, 1, 0x40, 0x6b, 0, 0, 0, 0, //
            0, 1, 0x40, 0x53, 0, 0, 0, 8, //
            0, 0x0f, 0x40, 0x54, 0, 0x10, 0x0a, 0, 0xff, 0xff, 0xff, 0xff,
        ];
        assert_eq!(parse_system_defined(tail), Some((8, 0x0010_0A00)));
        // Whatever comes first, at any length.
        let mut longer = vec![0, 0, 0, 2, 0, 1, 0, 0x3a, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        longer.extend_from_slice(tail);
        assert_eq!(parse_system_defined(&longer), Some((8, 0x0010_0A00)));
        // Cut off inside data1, the subtype alone, and nothing.
        assert_eq!(parse_system_defined(&tail[..tail.len() - 9]), None);
        assert_eq!(parse_system_defined(&tail[..24]), None);
        assert_eq!(parse_system_defined(&[]), None);
    }

    /// The offsets are not documented, so check them on the macOS the tests
    /// run on: what AppKit puts into a system-defined event has to come
    /// back out of its serialized form.
    #[test]
    fn serialized_layout_matches_appkit() {
        // Play down, volume-down up, mute down as a repeat, and a subtype
        // that isn't a media key.
        for (subtype, data1) in [(8i16, 0x0010_0A00isize), (8, 0x0001_0B00), (8, 0x0007_0A01), (7, 0x0000_0001)] {
            let mut seen = None;
            let made = unsafe {
                with_system_defined_event(subtype, data1, |ev| {
                    seen = Some((system_defined(ev), event_bytes(ev)));
                })
            };
            if !made {
                eprintln!("skipped: AppKit made no event here");
                return;
            }
            let (got, bytes) = seen.expect("the closure ran");
            assert_eq!(got, Some((subtype, data1)), "serialized event: {:02x?}", bytes.unwrap_or_default());
        }
    }
}
