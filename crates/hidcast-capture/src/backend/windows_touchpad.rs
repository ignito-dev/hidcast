//! The precision touchpad while control is taken (Windows).
//!
//! Windows gives a touchpad's two-finger scroll straight to the window
//! under the pointer (DirectManipulation, or a wheel message it makes for
//! that window). The low-level mouse hook never sees it, so it can't be
//! swallowed or forwarded like a wheel. Instead, while control is taken:
//!
//! - [`Touchpads`] reads the touchpad's own reports (Raw Input, usage page
//!   0x0D usage 0x05) and turns two fingers moving into scroll events, with
//!   [`crate::touchpad`].
//! - [`suppress_local`] turns off Windows' own two-finger scrolling and
//!   pinch-zoom, so the window under the pointer stays put, and
//!   [`restore_local`] turns them back on. The change is not saved to the
//!   user's settings, and a marker file lets the next start undo it if
//!   HIDCast dies in between ([`restore_leftover`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Devices::HumanInterfaceDevice::{
    HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_GetValueCaps, HidP_Input, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::Input::{GetRawInputDeviceInfoW, RIDI_PREPARSEDDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::touchpad::{Contact, FrameAssembler, ScrollConfig, TwoFingerScroll};

const PAGE_GENERIC: u16 = 0x01;
const PAGE_DIGITIZER: u16 = 0x0D;
const USAGE_X: u16 = 0x30;
const USAGE_Y: u16 = 0x31;
const USAGE_TIP_SWITCH: u16 = 0x42;
const USAGE_CONTACT_ID: u16 = 0x51;
const USAGE_CONTACT_COUNT: u16 = 0x54;

/// Scroll direction to use, read from the touchpad settings when control
/// is taken.
static NATURAL: AtomicBool = AtomicBool::new(true);

/// Where one finger slot's values are, and how to turn them into mm.
#[derive(Debug)]
struct Layout {
    /// Link collection of Contact Count.
    count: u16,
    /// Link collections of the finger slots, in report order.
    fingers: Vec<u16>,
    x: Axis,
    y: Axis,
}

#[derive(Clone, Copy, Debug)]
struct Axis {
    min: i32,
    mm_per_unit: f32,
}

impl Axis {
    fn from_caps(c: &HIDP_VALUE_CAPS) -> Self {
        let logical = (c.LogicalMax - c.LogicalMin).max(1) as f32;
        // A physical range of 0..0 means "the same as the logical one".
        let physical =
            if c.PhysicalMax > c.PhysicalMin { (c.PhysicalMax - c.PhysicalMin) as f32 } else { logical };
        // Unit exponent: a 4-bit two's complement number.
        let exp = c.UnitsExp & 0xF;
        let exp = if exp > 7 { exp as i32 - 16 } else { exp as i32 };
        let mm_per_physical = match c.Units {
            0x11 => 10. * 10f32.powi(exp),   // SI linear: centimetres
            0x13 => 25.4 * 10f32.powi(exp),  // English linear: inches
            _ => 0.,
        };
        let mm_per_unit = if mm_per_physical > 0. {
            physical * mm_per_physical / logical
        } else {
            // No usable units: guess a pad about 100 mm across.
            100. / logical
        };
        Self { min: c.LogicalMin, mm_per_unit }
    }

    fn mm(&self, v: u32) -> f32 {
        (v as i32 - self.min) as f32 * self.mm_per_unit
    }
}

struct Device {
    /// Preparsed data, kept as `u64`s so it is aligned.
    preparsed: Vec<u64>,
    layout: Layout,
}

impl Device {
    fn pp(&self) -> PHIDP_PREPARSED_DATA {
        PHIDP_PREPARSED_DATA(self.preparsed.as_ptr() as isize)
    }

    fn open(handle: HANDLE) -> Option<Self> {
        unsafe {
            let mut size = 0u32;
            GetRawInputDeviceInfoW(Some(handle), RIDI_PREPARSEDDATA, None, &mut size);
            if size == 0 {
                return None;
            }
            let mut preparsed = vec![0u64; (size as usize).div_ceil(8)];
            let n = GetRawInputDeviceInfoW(
                Some(handle),
                RIDI_PREPARSEDDATA,
                Some(preparsed.as_mut_ptr().cast()),
                &mut size,
            );
            if n == u32::MAX || n == 0 {
                return None;
            }
            let pp = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(pp, &mut caps) != HIDP_STATUS_SUCCESS {
                return None;
            }
            let mut len = caps.NumberInputValueCaps;
            let mut values = vec![HIDP_VALUE_CAPS::default(); len as usize];
            if HidP_GetValueCaps(HidP_Input, values.as_mut_ptr(), &mut len, pp) != HIDP_STATUS_SUCCESS {
                return None;
            }
            values.truncate(len as usize);
            let layout = layout(&values)?;
            log::info!("[touchpad] {} finger slots, {:?} / {:?}", layout.fingers.len(), layout.x, layout.y);
            Some(Self { preparsed, layout })
        }
    }

    /// One report: its Contact Count and finger slots, or `None` if it isn't
    /// a touch report.
    fn read(&self, report: &mut [u8]) -> Option<(u32, Vec<(Contact, bool)>)> {
        let pp = self.pp();
        let value = |page: u16, link: u16, usage: u16, report: &[u8]| -> Option<u32> {
            let mut v = 0u32;
            let st = unsafe { HidP_GetUsageValue(HidP_Input, page, Some(link), usage, &mut v, pp, report) };
            (st == HIDP_STATUS_SUCCESS).then_some(v)
        };
        let count = value(PAGE_DIGITIZER, self.layout.count, USAGE_CONTACT_COUNT, report)?;
        let mut slots = Vec::with_capacity(self.layout.fingers.len());
        for &link in &self.layout.fingers {
            let (Some(x), Some(y)) = (value(PAGE_GENERIC, link, USAGE_X, report), value(PAGE_GENERIC, link, USAGE_Y, report))
            else {
                continue;
            };
            let id = value(PAGE_DIGITIZER, link, USAGE_CONTACT_ID, report).unwrap_or(link as u32);
            let mut usages = [0u16; 16];
            let mut n = usages.len() as u32;
            let st = unsafe {
                HidP_GetUsages(HidP_Input, PAGE_DIGITIZER, Some(link), usages.as_mut_ptr(), &mut n, pp, report)
            };
            let tip = st == HIDP_STATUS_SUCCESS && usages[..n as usize].contains(&USAGE_TIP_SWITCH);
            slots.push((Contact { id, x: self.layout.x.mm(x), y: self.layout.y.mm(y) }, tip));
        }
        Some((count, slots))
    }
}

/// The finger slots: link collections with both an X and a Y.
fn layout(values: &[HIDP_VALUE_CAPS]) -> Option<Layout> {
    let usage = |c: &HIDP_VALUE_CAPS| unsafe { if c.IsRange { c.Anonymous.Range.UsageMin } else { c.Anonymous.NotRange.Usage } };
    let find = |page: u16, u: u16| values.iter().filter(move |c| c.UsagePage == page && usage(c) == u);
    let count = find(PAGE_DIGITIZER, USAGE_CONTACT_COUNT).next()?.LinkCollection;
    let ys: Vec<u16> = find(PAGE_GENERIC, USAGE_Y).map(|c| c.LinkCollection).collect();
    let mut fingers: Vec<u16> = find(PAGE_GENERIC, USAGE_X).map(|c| c.LinkCollection).filter(|l| ys.contains(l)).collect();
    fingers.sort_unstable();
    fingers.dedup();
    let x = Axis::from_caps(find(PAGE_GENERIC, USAGE_X).next()?);
    let y = Axis::from_caps(find(PAGE_GENERIC, USAGE_Y).next()?);
    (!fingers.is_empty()).then_some(Layout { count, fingers, x, y })
}

/// Every touchpad seen, and the scroll gesture in progress.
#[derive(Default)]
pub(super) struct Touchpads {
    /// `None`: tried, not a touchpad we can read.
    devices: HashMap<isize, Option<Device>>,
    frames: FrameAssembler,
    scroll: TwoFingerScroll,
}

impl Touchpads {
    /// One Raw Input HID packet (`count` reports of `size` bytes) from
    /// `handle`. Returns scroll units for the target, if any.
    pub(super) fn input(&mut self, handle: HANDLE, size: usize, count: usize, data: &mut [u8]) -> (i32, i32) {
        let dev = self.devices.entry(handle.0 as isize).or_insert_with(|| Device::open(handle));
        let Some(dev) = dev else { return (0, 0) };
        self.scroll.cfg = ScrollConfig { natural: NATURAL.load(Ordering::Relaxed), ..ScrollConfig::default() };
        let (mut v, mut h) = (0, 0);
        for report in data.chunks_exact_mut(size.max(1)).take(count) {
            let Some((n, slots)) = dev.read(report) else { continue };
            if let Some(frame) = self.frames.report(n, &slots) {
                let (dv, dh) = self.scroll.frame(&frame);
                v += dv;
                h += dh;
            }
        }
        (v, h)
    }

    /// Control returned: forget any gesture in progress.
    pub(super) fn reset(&mut self) {
        self.frames.reset();
        self.scroll.reset();
    }
}

// ------------------------------------------------- Windows' own gestures ---

/// `TOUCHPAD_PARAMETERS` (WinUser.h, Windows 11), which the `windows` crate
/// doesn't have yet. The two `BOOL` bit-field groups are `flags1`/`flags2`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct TouchpadParameters {
    version_number: u32,
    max_supported_contacts: u32,
    legacy_touchpad_features: u32,
    /// touchpadPresent, legacyTouchpadPresent, externalMousePresent,
    /// touchpadEnabled, touchpadActive, feedbackSupported, clickForceSupported.
    flags1: u32,
    /// allowActiveWhenMousePresent, feedbackEnabled, tapEnabled,
    /// tapAndDragEnabled, twoFingerTapEnabled, rightClickZoneEnabled,
    /// mouseAccelSettingHonored, panEnabled, zoomEnabled, scrollDirectionReversed.
    flags2: u32,
    sensitivity_level: u32,
    cursor_speed: u32,
    feedback_intensity: u32,
    click_force: u32,
    right_click_zone_width: u32,
    right_click_zone_height: u32,
}

const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;
const PAN_ENABLED: u32 = 1 << 7;
const ZOOM_ENABLED: u32 = 1 << 8;
const SCROLL_DIRECTION_REVERSED: u32 = 1 << 9;

/// The gestures [`suppress_local`] turned off (0: none).
static SUPPRESSED: AtomicU32 = AtomicU32::new(0);

fn get_params() -> Option<TouchpadParameters> {
    let mut p = TouchpadParameters { version_number: 1, ..Default::default() };
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETTOUCHPADPARAMETERS),
            std::mem::size_of::<TouchpadParameters>() as u32,
            Some((&mut p as *mut TouchpadParameters).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .inspect_err(|e| log::info!("[touchpad] can't read the touchpad settings (Windows 10?): {e}"))
    .ok()?;
    Some(p)
}

/// Applies `p` for this session only: not written to the user's settings.
fn set_params(p: &mut TouchpadParameters) -> bool {
    let r = unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_SETTOUCHPADPARAMETERS),
            std::mem::size_of::<TouchpadParameters>() as u32,
            Some((p as *mut TouchpadParameters).cast()),
            SPIF_SENDCHANGE,
        )
    };
    if let Err(e) = &r {
        log::warn!("[touchpad] can't change the touchpad settings: {e}");
    }
    r.is_ok()
}

fn marker() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("HIDCast").join("touchpad-gestures-off"))
}

/// Control taken: turn off two-finger scrolling and pinch-zoom (whichever
/// are on), and note the scroll direction for [`Touchpads`].
pub(super) fn suppress_local() {
    // Without them (Windows 10), the touchpad still scrolls locally too.
    let Some(mut p) = get_params() else { return };
    NATURAL.store(p.flags2 & SCROLL_DIRECTION_REVERSED == 0, Ordering::Relaxed);
    let on = p.flags2 & (PAN_ENABLED | ZOOM_ENABLED);
    if on == 0 || SUPPRESSED.load(Ordering::SeqCst) != 0 {
        return;
    }
    // Written first: if HIDCast dies before restore_local, the next start
    // turns the gestures back on.
    if let Some(m) = marker() {
        let _ = std::fs::create_dir_all(m.parent().unwrap_or(&m));
        let _ = std::fs::write(&m, on.to_string());
    }
    p.flags2 &= !on;
    log::info!("[touchpad] Windows' own gestures off while in control (flags {on:#x}), natural scrolling: {}", NATURAL.load(Ordering::Relaxed));
    if set_params(&mut p) {
        SUPPRESSED.store(on, Ordering::SeqCst);
    } else if let Some(m) = marker() {
        let _ = std::fs::remove_file(m);
    }
}

/// Control returned (or capture stopped): turn back on what
/// [`suppress_local`] turned off.
pub(super) fn restore_local() {
    let on = SUPPRESSED.swap(0, Ordering::SeqCst);
    if on != 0 {
        turn_on(on);
    }
}

/// At start: a marker means a previous run turned gestures off and never
/// turned them back on.
pub(super) fn restore_leftover() {
    let Some(m) = marker() else { return };
    let Ok(s) = std::fs::read_to_string(&m) else { return };
    let on = s.trim().parse::<u32>().unwrap_or(PAN_ENABLED | ZOOM_ENABLED) & (PAN_ENABLED | ZOOM_ENABLED);
    log::warn!("[touchpad] turning back on the touchpad gestures a previous run left off");
    turn_on(on);
}

fn turn_on(on: u32) {
    if let Some(mut p) = get_params() {
        p.flags2 |= on;
        set_params(&mut p);
    }
    if let Some(m) = marker() {
        let _ = std::fs::remove_file(m);
    }
}
