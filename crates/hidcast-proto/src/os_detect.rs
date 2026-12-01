//! Target OS detection from USB enumeration (PLAN.md §6a).
//!
//! The receiver can't ask the target PC what it runs, but every OS's USB
//! stack enumerates a device a little differently. The firmware feeds every
//! SETUP packet it receives into an [`OsFingerprint`] (see
//! `firmware/src/usb/os.rs`) and reports [`classify`]'s verdict over the
//! sealed session as [`crate::msg::DeviceMsg::TargetOs`] and in
//! [`crate::usb::DeviceInfo::target_os`].
//!
//! **It's a hint, not truth.** Hubs, KVMs, VMs and USB-redirecting remote
//! desktops can change what the receiver sees. Layout can't be detected.
//!
//! # Signals, strongest first
//!
//! 1. **Boot protocol** → [`TargetOs::Bios`]. A HID `SET_PROTOCOL(Boot)` on
//!    the keyboard or mouse interface. BIOS/UEFI keyboard drivers select boot
//!    protocol (EDK2 `UsbKbDxe` `InitUSBKeyboard` does it unconditionally);
//!    Windows, macOS and Linux drive the report protocol.
//! 2. **MS OS descriptors** → [`TargetOs::Windows`]. Only Windows (8.1+)
//!    reads the MS OS 2.0 descriptor set: a vendor, device-recipient IN with
//!    `bRequest` = our vendor code ([`crate::usb::MSOS_VENDOR_CODE`]) and
//!    `wIndex` = 7 (Microsoft, "Microsoft OS 2.0 Descriptors Specification").
//!    The MS OS 1.0 string descriptor (index 0xEE) is Windows-only too. Note
//!    that Linux and macOS also read the BOS descriptor, so a BOS request
//!    alone means nothing. Windows may cache these per VID/PID/bcdDevice
//!    (`usbflags`), so a re-plug may skip them; then rule 3 still applies.
//! 3. **String-descriptor wLength pattern** → QMK's heuristic, ported
//!    as-is from `quantum/os_detection.c` (`process_wlength`, QMK
//!    firmware, 2022 Ruslan Sayfutdinov). QMK counts the wLength of every
//!    GET_DESCRIPTOR(String) (call site in
//!    `tmk_core/protocol/usb_descriptor.c`) and updates a running guess on
//!    each one once three have arrived:
//!    - Windows: at least two 0xFF and at least one 0x04.
//!    - Linux: every request is 0xFF. Linux's `usb_string()` always reads
//!      255 bytes. QMK also maps a PS5 (three 0x02, one 0x04, no 0xFF) and
//!      Quest 2 / Switch (0xFF but no 0x02 or 0x04) to Linux.
//!    - macOS: at least five requests, the last 0xFF, at least one 0xFF and
//!      at least two 0x02 (macOS reads the 2-byte header first).
//!    - Also macOS: exactly four requests, two 0x02, no 0xFF. QMK calls
//!      this one iOS/iPadOS; see "Apple hosts" below.
//!
//!    QMK only replaces its guess with a definite one (never with "unsure"),
//!    so the guess depends on the order; [`OsFingerprint`] keeps it running
//!    the same way.
//!
//! # Apple hosts
//!
//! A Mac and an iPhone or iPad read strings the same way: the 2-byte header,
//! then the whole descriptor. QMK tells them apart by a request that is
//! *missing*: in its captures a Mac follows up with one 255-byte read, and
//! iOS doesn't. That is the one place this port departs from QMK. A Mac on
//! macOS 27 matched the iOS pattern and stayed there, with two different
//! dongles, so the missing read no longer means iOS.
//!
//! Until a capture shows a request that only one of the two sends, every
//! Apple host is reported as [`TargetOs::MacOs`], the likelier target of
//! the two, and nothing detects [`TargetOs::Ios`]. An iPhone or iPad target
//! therefore reads as a Mac. The two share a key set
//! ([`TargetOs::is_apple`]), so what that costs is the name shown and
//! macros limited to `ios`.
//!
//! Everything else (first device-descriptor wLength 64 vs 8, config wLength,
//! GET_STATUS, SET_IDLE, the Windows HID-report-descriptor wLength + 64
//! quirk, `SET_PROTOCOL(Report)`) is recorded in the fingerprint but not yet
//! used. Collect fingerprints (the `usb-log` build logs them; dev firmware
//! serves them on [`crate::usb::request::GET_OS_FINGERPRINT`]) before using
//! them.

use serde::{Deserialize, Serialize};

/// What the receiver believes the target PC runs.
///
/// Wire encoding (postcard): the variant index as one byte. **Append new
/// variants only**: older hosts drop frames they can't decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TargetOs {
    /// Not enumerated yet, or no pattern matched.
    #[default]
    Unknown,
    Windows,
    MacOs,
    Linux,
    /// iOS / iPadOS. Not detected: an iPhone or iPad target is reported as
    /// [`TargetOs::MacOs`] (module docs, "Apple hosts").
    Ios,
    /// BIOS / UEFI firmware (the host selected HID boot protocol).
    Bios,
}

impl TargetOs {
    pub const ALL: [TargetOs; 6] =
        [TargetOs::Unknown, TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux, TargetOs::Ios, TargetOs::Bios];

    /// Stable lower-case identifier (settings files, CLI).
    pub fn id(self) -> &'static str {
        match self {
            TargetOs::Unknown => "unknown",
            TargetOs::Windows => "windows",
            TargetOs::MacOs => "macos",
            TargetOs::Linux => "linux",
            TargetOs::Ios => "ios",
            TargetOs::Bios => "bios",
        }
    }

    /// Inverse of [`TargetOs::id`].
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.id() == s.trim())
    }

    /// Short human-readable description of the target.
    pub fn label(self) -> &'static str {
        match self {
            TargetOs::Unknown => "Unknown",
            TargetOs::Windows => "Windows PC",
            TargetOs::MacOs => "Mac",
            TargetOs::Linux => "Linux PC",
            TargetOs::Ios => "iPhone / iPad",
            TargetOs::Bios => "BIOS / UEFI",
        }
    }

    /// The ⌘ key is the main shortcut modifier (Mac, iOS).
    pub fn is_apple(self) -> bool {
        matches!(self, TargetOs::MacOs | TargetOs::Ios)
    }

    pub(crate) fn to_u8(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_u8(v: u8) -> Self {
        Self::ALL.get(v as usize).copied().unwrap_or(TargetOs::Unknown)
    }
}

/// One SETUP packet, abridged (wIndex dropped). A bus reset merged into the
/// same enumeration is recorded as [`SetupRecord::RESET`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupRecord {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub length: u16,
}

impl SetupRecord {
    /// Marker for a bus reset (not a valid SETUP: bmRequestType 0xFF).
    pub const RESET: SetupRecord = SetupRecord { request_type: 0xFF, request: 0xFF, value: 0, length: 0 };

    pub fn is_reset(&self) -> bool {
        *self == Self::RESET
    }
}

/// SETUP packets kept verbatim per enumeration.
pub const FINGERPRINT_RING: usize = 24;

/// Raw enumeration fingerprint since the current enumeration began. Pure
/// state machine: feed it [`OsFingerprint::observe`] /
/// [`OsFingerprint::bus_reset`], then [`classify`] it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsFingerprint {
    /// Bus resets merged into this enumeration (resets before SET_ADDRESS
    /// are part of the same enumeration, e.g. Windows/Linux reset after the
    /// first 64-byte device-descriptor read).
    pub resets: u8,
    /// SETUP packets seen (saturating).
    pub setups: u16,
    /// The first [`FINGERPRINT_RING`] SETUPs (and reset markers).
    pub first: heapless::Vec<SetupRecord, FINGERPRINT_RING>,

    /// GET_DESCRIPTOR(String) requests, and QMK's wLength counters.
    pub str_reqs: u8,
    pub str_02: u8,
    pub str_04: u8,
    pub str_ff: u8,
    pub str_last_len: u16,
    /// QMK's running guess (see the module docs), as a [`TargetOs`] index.
    pub qmk_guess: u8,

    /// MS OS 2.0 descriptor-set requests (Windows).
    pub msos2: u8,
    /// MS OS 1.0 string descriptor (index 0xEE) requests (Windows).
    pub msos1: u8,
    pub bos_reqs: u8,
    pub dev_desc_reqs: u8,
    /// wLength of the first GET_DESCRIPTOR(Device) (64 on Windows/Linux).
    pub first_dev_desc_len: Option<u16>,
    pub config_reqs: u8,
    pub first_config_len: Option<u16>,
    pub qualifier_reqs: u8,
    /// GET_DESCRIPTOR(HID Report) requests and the first one's wLength.
    pub report_desc_reqs: u8,
    pub first_report_desc_len: Option<u16>,
    pub get_status: u8,
    pub set_address: u8,
    pub set_idle: u8,
    /// SET_CONFIGURATION with a non-zero value seen.
    pub configured: bool,
    /// HID SET_PROTOCOL(Boot) seen on any interface.
    pub boot_protocol: bool,
    /// HID SET_PROTOCOL(Report) seen on any interface.
    pub report_protocol: bool,
}

/// Largest postcard encoding of an [`OsFingerprint`].
pub const FINGERPRINT_MAX_LEN: usize = 256;

mod req {
    pub const GET_STATUS: u8 = 0x00;
    pub const SET_ADDRESS: u8 = 0x05;
    pub const GET_DESCRIPTOR: u8 = 0x06;
    pub const SET_CONFIGURATION: u8 = 0x09;
    pub const HID_SET_IDLE: u8 = 0x0A;
    pub const HID_SET_PROTOCOL: u8 = 0x0B;
}

mod dt {
    pub const DEVICE: u8 = 0x01;
    pub const CONFIGURATION: u8 = 0x02;
    pub const STRING: u8 = 0x03;
    pub const DEVICE_QUALIFIER: u8 = 0x06;
    pub const BOS: u8 = 0x0F;
    pub const HID_REPORT: u8 = 0x22;
}

/// The MS OS 1.0 string descriptor index.
const MSOS1_STRING_INDEX: u8 = 0xEE;
/// wIndex of the MS OS 2.0 descriptor-set request.
const MSOS2_DESCRIPTOR_INDEX: u16 = 7;

fn inc(c: &mut u8) {
    *c = c.saturating_add(1);
}

impl OsFingerprint {
    pub const fn new() -> Self {
        Self {
            resets: 0,
            setups: 0,
            first: heapless::Vec::new(),
            str_reqs: 0,
            str_02: 0,
            str_04: 0,
            str_ff: 0,
            str_last_len: 0,
            qmk_guess: 0,
            msos2: 0,
            msos1: 0,
            bos_reqs: 0,
            dev_desc_reqs: 0,
            first_dev_desc_len: None,
            config_reqs: 0,
            first_config_len: None,
            qualifier_reqs: 0,
            report_desc_reqs: 0,
            first_report_desc_len: None,
            get_status: 0,
            set_address: 0,
            set_idle: 0,
            configured: false,
            boot_protocol: false,
            report_protocol: false,
        }
    }

    /// QMK's running guess.
    pub fn qmk_guess(&self) -> TargetOs {
        TargetOs::from_u8(self.qmk_guess)
    }

    /// A USB bus reset. Resets before the host assigned an address belong
    /// to the same enumeration and are merged; any later one starts a new
    /// fingerprint (re-plug, reboot, KVM switch, OS taking over from the
    /// BIOS).
    pub fn bus_reset(&mut self) {
        if self.set_address > 0 {
            *self = Self::new();
        }
        inc(&mut self.resets);
        let _ = self.first.push(SetupRecord::RESET);
    }

    /// Feed one SETUP packet (the raw 8 bytes) with the MS OS 2.0 vendor
    /// code this device advertises in its BOS descriptor.
    pub fn observe(&mut self, setup: &[u8; 8], msos_vendor_code: u8) {
        let request_type = setup[0];
        let request = setup[1];
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let length = u16::from_le_bytes([setup[6], setup[7]]);
        self.setups = self.setups.saturating_add(1);
        let _ = self.first.push(SetupRecord { request_type, request, value, length });

        let [desc_index, desc_type] = value.to_le_bytes();
        match (request_type, request) {
            // Standard, device, IN.
            (0x80, req::GET_DESCRIPTOR) => match desc_type {
                dt::DEVICE => {
                    inc(&mut self.dev_desc_reqs);
                    self.first_dev_desc_len.get_or_insert(length);
                }
                dt::CONFIGURATION => {
                    inc(&mut self.config_reqs);
                    self.first_config_len.get_or_insert(length);
                }
                dt::STRING => {
                    if desc_index == MSOS1_STRING_INDEX {
                        inc(&mut self.msos1);
                    }
                    self.string_wlength(length);
                }
                dt::DEVICE_QUALIFIER => inc(&mut self.qualifier_reqs),
                dt::BOS => inc(&mut self.bos_reqs),
                _ => {}
            },
            (0x80, req::GET_STATUS) => inc(&mut self.get_status),
            // Standard, interface, IN: HID class descriptors.
            (0x81, req::GET_DESCRIPTOR) if desc_type == dt::HID_REPORT => {
                inc(&mut self.report_desc_reqs);
                self.first_report_desc_len.get_or_insert(length);
            }
            // Standard, device, OUT.
            (0x00, req::SET_ADDRESS) => inc(&mut self.set_address),
            (0x00, req::SET_CONFIGURATION) if value != 0 => self.configured = true,
            // Class, interface, OUT: HID.
            (0x21, req::HID_SET_IDLE) => inc(&mut self.set_idle),
            (0x21, req::HID_SET_PROTOCOL) => match value {
                0 => self.boot_protocol = true,
                _ => self.report_protocol = true,
            },
            // Vendor, device, IN: the MS OS 2.0 descriptor set.
            (0xC0, r) if r == msos_vendor_code && index == MSOS2_DESCRIPTOR_INDEX => inc(&mut self.msos2),
            _ => {}
        }
    }

    /// QMK `process_wlength`, the same logic except that its iOS pattern
    /// gives macOS (module docs, "Apple hosts").
    fn string_wlength(&mut self, w_length: u16) {
        inc(&mut self.str_reqs);
        self.str_last_len = w_length;
        match w_length {
            0x02 => inc(&mut self.str_02),
            0x04 => inc(&mut self.str_04),
            0xFF => inc(&mut self.str_ff),
            _ => {}
        }
        let (n, c02, c04, cff) = (self.str_reqs, self.str_02, self.str_04, self.str_ff);
        let mut guess = TargetOs::Unknown;
        if n >= 3 {
            if cff >= 2 && c04 >= 1 {
                guess = TargetOs::Windows;
            } else if n == cff {
                guess = TargetOs::Linux;
            } else if n >= 5 && w_length == 0xFF && cff >= 1 && c02 >= 2 {
                guess = TargetOs::MacOs;
            } else if n == 4 && cff == 0 && c02 == 2 {
                // QMK: "iOS and iPadOS don't have the last 0xFF packet."
                // Neither does macOS 27, so this can't be told from a Mac.
                guess = TargetOs::MacOs;
            } else if cff == 0 && c02 == 3 && c04 == 1 {
                // QMK: "This is actually PS5."
                guess = TargetOs::Linux;
            } else if cff >= 1 && c02 == 0 && c04 == 0 {
                // QMK: "This is actually Quest 2 or Nintendo Switch."
                guess = TargetOs::Linux;
            }
        }
        if guess != TargetOs::Unknown {
            self.qmk_guess = guess.to_u8();
        }
    }
}

/// Classify a fingerprint (see the module docs for the rules).
pub fn classify(fp: &OsFingerprint) -> TargetOs {
    if fp.boot_protocol {
        TargetOs::Bios
    } else if fp.msos2 > 0 || fp.msos1 > 0 {
        TargetOs::Windows
    } else {
        fp.qmk_guess()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VC: u8 = crate::usb::MSOS_VENDOR_CODE;

    fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> [u8; 8] {
        let v = value.to_le_bytes();
        let i = index.to_le_bytes();
        let l = length.to_le_bytes();
        [request_type, request, v[0], v[1], i[0], i[1], l[0], l[1]]
    }
    fn get_desc(ty: u8, idx: u8, len: u16) -> [u8; 8] {
        setup(0x80, 6, u16::from_le_bytes([idx, ty]), if ty == 3 && idx != 0 { 0x0409 } else { 0 }, len)
    }
    fn string(idx: u8, len: u16) -> [u8; 8] {
        get_desc(3, idx, len)
    }
    const SET_ADDRESS: [u8; 8] = [0x00, 5, 7, 0, 0, 0, 0, 0];
    const SET_CONFIG: [u8; 8] = [0x00, 9, 1, 0, 0, 0, 0, 0];

    fn run(fp: &mut OsFingerprint, setups: &[[u8; 8]]) -> TargetOs {
        for s in setups {
            fp.observe(s, VC);
        }
        classify(fp)
    }

    /// Typical prologue: reset, device descriptor, reset, address,
    /// device + config descriptors.
    fn prologue(first_dev_len: u16) -> OsFingerprint {
        let mut fp = OsFingerprint::new();
        fp.bus_reset();
        fp.observe(&get_desc(1, 0, first_dev_len), VC);
        fp.bus_reset();
        for s in [SET_ADDRESS, get_desc(1, 0, 18), get_desc(2, 0, 9), get_desc(2, 0, 0x6B)] {
            fp.observe(&s, VC);
        }
        fp
    }

    /// Fixtures: string-descriptor wLength sequences shaped like QMK's
    /// rules and test vectors (QMK's comments: Linux sends three 0xFF; iOS
    /// lacks the final 0xFF that older macOS sends). Replace with captured
    /// fingerprints as they come in.
    fn strings(fp: &mut OsFingerprint, lens: &[u16]) -> TargetOs {
        let setups: std::vec::Vec<_> =
            lens.iter().enumerate().map(|(i, &l)| string(if i == 0 { 0 } else { (i % 3) as u8 + 1 }, l)).collect();
        run(fp, &setups)
    }

    #[test]
    fn qmk_linux_all_ff() {
        let mut fp = prologue(64);
        assert_eq!(strings(&mut fp, &[0xFF, 0xFF, 0xFF]), TargetOs::Linux);
        assert_eq!(run(&mut fp, &[SET_CONFIG]), TargetOs::Linux);
        assert_eq!(fp.first_dev_desc_len, Some(64));
        assert_eq!(fp.resets, 2, "pre-address resets merge");
    }

    #[test]
    fn qmk_windows() {
        let mut fp = prologue(64);
        assert_eq!(strings(&mut fp, &[0xFF, 0x04, 0xFF, 0xFF]), TargetOs::Windows);
    }

    #[test]
    fn qmk_macos() {
        let mut fp = prologue(8);
        assert_eq!(strings(&mut fp, &[0x02, 0x02, 0x02, 0x1C, 0xFF]), TargetOs::MacOs);
    }

    /// QMK's own macOS vectors (`quantum/os_detection/tests`), two and
    /// three strings, Sequoia's doubled 0xFF and an enumeration seen twice.
    #[test]
    fn qmk_macos_vectors() {
        let vectors: [&[u16]; 5] = [
            &[0x02, 0x24, 0x02, 0x28, 0xFF],
            &[0x02, 0x42, 0x02, 0x1C, 0x02, 0x1A, 0xFF],
            &[0x02, 0x32, 0x02, 0x24, 0x101, 0xFF],
            &[0x02, 0x4E, 0x02, 0x1C, 0x02, 0x1A, 0xFF, 0xFF],
            &[0x02, 0x4E, 0x02, 0x1C, 0x02, 0x1A, 0xFF, 0x02, 0x42, 0x02, 0x1C, 0x02, 0x1A, 0xFF],
        ];
        for v in vectors {
            let mut fp = prologue(8);
            assert_eq!(strings(&mut fp, v), TargetOs::MacOs, "{v:x?}");
        }
    }

    /// A Mac that never sends the 255-byte read, as macOS 27 doesn't. Not a
    /// capture: three strings read the Apple way, header then the whole
    /// descriptor. QMK calls the first four of these iOS.
    #[test]
    fn mac_without_the_ff_read() {
        let mut fp = prologue(8);
        assert_eq!(strings(&mut fp, &[0x02, 0x10, 0x02, 0x10, 0x02, 0x22]), TargetOs::MacOs);
        assert_eq!(run(&mut fp, &[SET_CONFIG]), TargetOs::MacOs);
        // A late 255-byte read changes nothing.
        assert_eq!(strings(&mut fp, &[0xFF]), TargetOs::MacOs);
    }

    /// QMK's iOS vectors: no request tells them from the Mac above, so
    /// they are reported as a Mac, and nothing yields `Ios`.
    #[test]
    fn apple_pattern_is_never_ios() {
        for v in [[0x02, 0x24, 0x02, 0x28], [0x02, 0x10, 0x02, 0x0E], [0x02, 0x0E, 0x02, 0x0E]] {
            let mut fp = prologue(8);
            for (i, &l) in v.iter().enumerate() {
                assert_ne!(strings(&mut fp, &[l]), TargetOs::Ios, "{v:x?} after {}", i + 1);
            }
            assert_eq!(classify(&fp), TargetOs::MacOs, "{v:x?}");
        }
    }

    #[test]
    fn qmk_consoles_are_linux() {
        let mut ps5 = prologue(64);
        assert_eq!(strings(&mut ps5, &[0x02, 0x04, 0x02, 0x02]), TargetOs::Linux);
        let mut switch = prologue(64);
        assert_eq!(strings(&mut switch, &[0xFF, 0x1C, 0x22]), TargetOs::Linux);
    }

    #[test]
    fn qmk_guess_is_sticky_and_order_dependent() {
        // Linux after three 0xFF; a later non-matching request keeps it.
        let mut fp = prologue(64);
        assert_eq!(strings(&mut fp, &[0xFF, 0xFF, 0xFF, 0x1C]), TargetOs::Linux);
        // Fewer than three string requests: no guess at all.
        let mut fp = prologue(64);
        assert_eq!(strings(&mut fp, &[0xFF, 0xFF]), TargetOs::Unknown);
    }

    #[test]
    fn msos2_request_means_windows() {
        let mut fp = prologue(64);
        // BOS alone is not a Windows signal (Linux/macOS read it too).
        assert_eq!(run(&mut fp, &[get_desc(0x0F, 0, 5), get_desc(0x0F, 0, 0x21)]), TargetOs::Unknown);
        // Linux-looking strings, but the MS OS 2.0 set request wins.
        strings(&mut fp, &[0xFF, 0xFF, 0xFF]);
        assert_eq!(classify(&fp), TargetOs::Linux);
        assert_eq!(run(&mut fp, &[setup(0xC0, VC, 0, 7, 0xB2)]), TargetOs::Windows);
        assert_eq!(fp.msos2, 1);
        // Some other vendor request with our code but wIndex != 7: no.
        let mut fp = prologue(64);
        assert_eq!(run(&mut fp, &[setup(0xC0, VC, 0, 6, 8), setup(0xC1, VC, 0, 7, 8)]), TargetOs::Unknown);
    }

    #[test]
    fn msos1_string_means_windows() {
        let mut fp = prologue(64);
        assert_eq!(run(&mut fp, &[string(0xEE, 0x12)]), TargetOs::Windows);
    }

    #[test]
    fn boot_protocol_means_bios_and_wins() {
        // Typical BIOS: no strings, config read, SET_PROTOCOL(Boot), SET_IDLE.
        let mut fp = prologue(8);
        let set_boot = setup(0x21, 0x0B, 0, 0, 0);
        assert_eq!(run(&mut fp, &[SET_CONFIG, set_boot, setup(0x21, 0x0A, 0, 0, 0)]), TargetOs::Bios);
        assert!(fp.boot_protocol && fp.configured);
        // UEFI that also reads strings like Linux: still BIOS.
        let mut fp = prologue(64);
        strings(&mut fp, &[0xFF, 0xFF, 0xFF]);
        assert_eq!(run(&mut fp, &[set_boot]), TargetOs::Bios);
        // SET_PROTOCOL(Report) is not boot.
        let mut fp = prologue(64);
        assert_eq!(run(&mut fp, &[setup(0x21, 0x0B, 1, 0, 0)]), TargetOs::Unknown);
        assert!(fp.report_protocol);
    }

    #[test]
    fn reset_after_address_starts_over() {
        let mut fp = prologue(64);
        run(&mut fp, &[setup(0x21, 0x0B, 0, 0, 0)]);
        assert_eq!(classify(&fp), TargetOs::Bios);
        // The OS takes over: bus reset, fresh enumeration.
        fp.bus_reset();
        assert_eq!(classify(&fp), TargetOs::Unknown);
        assert_eq!(fp.resets, 1);
        assert_eq!(fp.first.as_slice(), &[SetupRecord::RESET]);
        fp.observe(&get_desc(1, 0, 64), VC);
        fp.bus_reset();
        assert_eq!(fp.resets, 2);
        fp.observe(&SET_ADDRESS, VC);
        strings(&mut fp, &[0xFF, 0x04, 0xFF]);
        assert_eq!(classify(&fp), TargetOs::Windows);
    }

    #[test]
    fn records_details_and_ring_is_bounded() {
        let mut fp = prologue(64);
        run(&mut fp, &[setup(0x81, 6, 0x2200, 0, 0x3F + 0x40), get_desc(6, 0, 10), setup(0x80, 0, 0, 0, 2)]);
        assert_eq!(fp.first_report_desc_len, Some(0x7F));
        assert_eq!((fp.qualifier_reqs, fp.get_status, fp.config_reqs), (1, 1, 2));
        assert_eq!(fp.first_config_len, Some(9));
        for _ in 0..100 {
            fp.observe(&string(1, 0xFF), VC);
        }
        assert_eq!(fp.first.len(), FINGERPRINT_RING);
        assert_eq!(fp.setups, 5 + 3 + 100);
        assert_eq!(fp.str_reqs, 100);
    }

    #[test]
    fn fingerprint_encoding_fits() {
        let mut fp = OsFingerprint::new();
        fp.bus_reset();
        for i in 0..300u16 {
            fp.observe(&setup(0xC0, 0xFF, 0xFFFF - i, 7, 0xFFFF), 0xFF);
        }
        fp.first_dev_desc_len = Some(u16::MAX);
        fp.first_config_len = Some(u16::MAX);
        fp.first_report_desc_len = Some(u16::MAX);
        fp.str_last_len = u16::MAX;
        let mut buf = [0u8; FINGERPRINT_MAX_LEN];
        let enc = postcard::to_slice(&fp, &mut buf).expect("fits");
        assert_eq!(postcard::from_bytes::<OsFingerprint>(enc).unwrap(), fp);
    }

    #[test]
    fn target_os_ids_and_encoding() {
        for (i, o) in TargetOs::ALL.into_iter().enumerate() {
            assert_eq!(TargetOs::from_id(o.id()), Some(o));
            assert_eq!(TargetOs::from_u8(o.to_u8()), o);
            let mut buf = [0u8; 2];
            assert_eq!(postcard::to_slice(&o, &mut buf).unwrap(), &[i as u8], "stable wire index");
        }
        assert_eq!(TargetOs::from_id("plan9"), None);
        assert_eq!(TargetOs::from_u8(200), TargetOs::Unknown);
    }
}
