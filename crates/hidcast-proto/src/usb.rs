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
}

pub const DEVICE_INFO_MAX_LEN: usize = 64;
