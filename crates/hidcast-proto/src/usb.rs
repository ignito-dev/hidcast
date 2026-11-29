//! USB identity and the vendor (management) interface.
//!
//! The firmware exposes a vendor-class interface (0xFF) with WinUSB MS OS 2.0
//! descriptors so the host app can talk to it on every OS without drivers.
//! Requests are control transfers: `bmRequestType = Vendor | Interface`.

use serde::{Deserialize, Serialize};

/// pid.codes VID with a *test* PID. Replace with an allocated PID before release.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;

pub const MANUFACTURER: &str = "HIDCast";
pub const PRODUCT: &str = "HIDCast Receiver";

/// Device interface GUID registered through the MS OS 2.0 descriptor.
pub const WINUSB_GUID: &str = "{A9C3D7E2-4B5F-4E8A-9C61-2D7B3F0E5A14}";

/// Vendor request codes (`bRequest`).
pub mod request {
    /// IN: postcard-encoded [`super::DeviceInfo`].
    pub const GET_INFO: u8 = 0x01;
    /// OUT, no data: reboot into the board's bootloader (UF2 / DFU).
    /// Firmware only honours this within [`super::ENTER_BOOTLOADER_WINDOW_MS`]
    /// of enumeration.
    pub const ENTER_BOOTLOADER: u8 = 0x02;
    /// OUT, no data: blink the LED.
    pub const IDENTIFY: u8 = 0x03;
    /// OUT, wValue = 0..=1: test mode that types a fixed string on the HID
    /// keyboard (bring-up only; compiled out of release firmware).
    pub const TEST_TYPE: u8 = 0x10;
}

pub const ENTER_BOOTLOADER_WINDOW_MS: u32 = 30_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub proto: u8,
    pub fw_version: (u8, u8, u8),
    /// Board profile name, e.g. "nicenano".
    pub board: heapless::String<24>,
    /// `None` when the key page is blank.
    pub dev_id: Option<u64>,
    /// Why the receiver last (re)started.
    pub last_reset: ResetInfo,
}

/// Cause of the last reset, captured by the firmware at boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetInfo {
    /// Raw nRF52840 POWER.RESETREAS (0 = power-on reset). The bootloader runs
    /// first and may already have cleared it, so 0 can also mean "unknown".
    pub resetreas: u32,
    /// The previous run ended in a panic or HardFault (marker kept in
    /// GPREGRET2 across the soft reset).
    pub panic: bool,
}

impl ResetInfo {
    pub const RESETPIN: u32 = 1 << 0;
    pub const DOG: u32 = 1 << 1;
    pub const SREQ: u32 = 1 << 2;
    pub const LOCKUP: u32 = 1 << 3;
    pub const OFF: u32 = 1 << 16;
    pub const VBUS: u32 = 1 << 20;

    /// Short human-readable summary.
    pub fn describe(&self) -> &'static str {
        if self.panic {
            "crash (panic/HardFault) — please report"
        } else if self.resetreas & Self::DOG != 0 {
            "watchdog (firmware hung) — please report"
        } else if self.resetreas & Self::LOCKUP != 0 {
            "CPU lockup — please report"
        } else if self.resetreas & Self::SREQ != 0 {
            "software reset (update / bootloader exit)"
        } else if self.resetreas & Self::RESETPIN != 0 {
            "reset pin"
        } else if self.resetreas & (Self::OFF | Self::VBUS) != 0 {
            "wake from off / USB power"
        } else {
            "power-on (plugged in)"
        }
    }
}

pub const DEVICE_INFO_MAX_LEN: usize = 64;
