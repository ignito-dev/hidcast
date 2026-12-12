//! USB identity and the vendor (management) interface.
//!
//! The firmware exposes a vendor-class interface (0xFF) with WinUSB MS OS 2.0
//! descriptors so the host app can talk to it on every OS without drivers.
//! Requests are control transfers: `bmRequestType = Vendor | Interface`.

use serde::{Deserialize, Serialize};

use crate::os_detect::TargetOs;

/// pid.codes VID with a *test* PID. Replace with an allocated PID before release.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;

pub const MANUFACTURER: &str = "HIDCast";
pub const PRODUCT: &str = "HIDCast Receiver";

/// `bRequest` Windows uses to fetch the MS OS 2.0 descriptor set (vendor,
/// device recipient, wIndex 7), advertised in the BOS descriptor. Distinct
/// from the interface-recipient requests in [`request`]. Also the Windows
/// signal in [`crate::os_detect`].
pub const MSOS_VENDOR_CODE: u8 = 0x20;

/// Device interface GUID registered through the MS OS 2.0 descriptor.
pub const WINUSB_GUID: &str = "{A9C3D7E2-4B5F-4E8A-9C61-2D7B3F0E5A14}";

/// Vendor request codes (`bRequest`).
pub mod request {
    /// IN: postcard-encoded [`super::DeviceInfo`].
    pub const GET_INFO: u8 = 0x01;
    /// OUT, no data: reboot into the board's bootloader (UF2 / DFU).
    /// **Dev firmware only** ([`super::Flavor::Dev`]); release firmware
    /// stalls it, because whoever is on USB (normally the target PC) could
    /// otherwise read the key page from the bootloader's `CURRENT.UF2`.
    /// Release firmware enters the bootloader only on the sealed
    /// [`crate::msg::HostMsg::EnterBootloader`] over an authenticated link.
    pub const ENTER_BOOTLOADER: u8 = 0x02;
    /// OUT, no data: blink the LED.
    pub const IDENTIFY: u8 = 0x03;
    /// IN: one byte, the receiver's Bluetooth link ([`super::LinkState`]).
    /// Receivers without `GET_LINK` support stall it. Release firmware
    /// answers it too: it tells whoever is on USB only what the receiver's
    /// light already shows.
    pub const GET_LINK: u8 = 0x04;
    /// OUT, wValue = 0..=1: test mode that types a fixed string on the HID
    /// keyboard (bring-up only; compiled out of release firmware).
    pub const TEST_TYPE: u8 = 0x10;
    /// IN: postcard-encoded [`crate::os_detect::OsFingerprint`] of the
    /// current enumeration (at most
    /// [`crate::os_detect::FINGERPRINT_MAX_LEN`] bytes), for collecting
    /// signatures to tune the OS classifier. **Dev firmware only**.
    pub const GET_OS_FINGERPRINT: u8 = 0x11;
    /// IN: postcard-encoded [`super::ClockSample`], for measuring the board's
    /// 32 MHz crystal and its low-frequency clock against the host's clock.
    /// **Dev firmware only**.
    pub const GET_CLOCK_SAMPLE: u8 = 0x12;
}

/// The receiver's Bluetooth link, as [`request::GET_LINK`] reports it: the
/// states its light shows. The host app reads it from a receiver plugged
/// into its own computer, to tell when another controller (a phone that was
/// just given the key) has connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkState {
    /// Bluetooth is not running (yet), or failed to start.
    Idle = 0,
    /// Nothing is connected: any controller can connect.
    Advertising = 1,
    /// Something is connected and has not proved that it holds the key.
    Connected = 2,
    /// A controller that holds the key is connected.
    SessionActive = 3,
}

impl LinkState {
    /// Decode a `GET_LINK` reply. `None`: empty, or a state this version
    /// doesn't know.
    pub fn decode(data: &[u8]) -> Option<Self> {
        match *data.first()? {
            0 => Some(LinkState::Idle),
            1 => Some(LinkState::Advertising),
            2 => Some(LinkState::Connected),
            3 => Some(LinkState::SessionActive),
            _ => None,
        }
    }
}

pub const LINK_STATE_LEN: usize = 1;

/// Firmware build flavor, see `firmware/build.sh`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Flavor {
    /// Test helpers on, USB `ENTER_BOOTLOADER` accepted at any time, panic
    /// reboots into the bootloader. **Not for deployment**: the target PC can
    /// reach the bootloader (and with it the key page).
    Dev,
    /// For deployment: the bootloader is reachable only over an
    /// authenticated BLE session (or by double-tapping RST).
    Release,
}

/// The firmware embeds `FLAVOR_MARKER` followed by `dev` or `release` and a
/// NUL in its image, so the host can tell a dev image apart before flashing
/// it (see `FlashImage::flavor`).
pub const FLAVOR_MARKER: &[u8] = b"HIDCAST-FLAVOR:";

impl Flavor {
    /// Find the flavor marker in a firmware image.
    pub fn from_image_bytes(data: &[u8]) -> Option<Self> {
        let i = data.windows(FLAVOR_MARKER.len()).position(|w| w == FLAVOR_MARKER)?;
        let rest = &data[i + FLAVOR_MARKER.len()..];
        let end = rest.iter().take(16).position(|&b| b == 0)?;
        core::str::from_utf8(&rest[..end]).ok().and_then(Self::parse)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Flavor::Dev => "dev",
            Flavor::Release => "release",
        }
    }

    /// Parse "dev" / "release" (e.g. the `hidcast-<board>.flavor` file).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "dev" => Some(Flavor::Dev),
            "release" => Some(Flavor::Release),
            _ => None,
        }
    }
}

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
    /// Build flavor. Trailing optional field for wire compatibility with
    /// older hosts (which ignore trailing bytes); `None` when read from
    /// older firmware that omits it (see [`DeviceInfo::decode`]).
    pub flavor: Option<Flavor>,
    /// The receiver's guess at the OS of the PC it is plugged into (see
    /// [`crate::os_detect`]); when read over USB by the host app, that is
    /// the host app's own machine. Trailing optional field; `None` from
    /// older firmware that omits it.
    pub target_os: Option<TargetOs>,
    /// Which 32.768 kHz clock the receiver's Bluetooth runs on. Trailing
    /// optional field; `None` from older firmware that omits it (which uses
    /// the RC oscillator unless built with `lfxo`).
    pub lf_clock: Option<LfClock>,
    /// How far the 32.768 kHz crystal ran from the 32 MHz crystal when the
    /// receiver checked it at boot, in ppm (positive = fast). With
    /// `lf_clock: Some(Rc)` and a value here, the crystal was found but was
    /// too far off ([`LF_CRYSTAL_MAX_PPM`]). `None` when there is no crystal,
    /// the check was skipped (`lfxo` / `lfrc` builds), or from older firmware
    /// that omits this field. Trailing optional field.
    pub lf_crystal_ppm: Option<i16>,
}

/// The receiver uses its 32.768 kHz crystal only if, at boot, it runs within
/// this many ppm of the 32 MHz crystal; otherwise the calibrated RC
/// oscillator. The firmware tells the Bluetooth controller the crystal is
/// good to ±50 ppm, so one further off makes the radio listen at the wrong
/// moments.
pub const LF_CRYSTAL_MAX_PPM: i16 = 100;

/// The receiver's low-frequency (32.768 kHz) clock source, chosen at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LfClock {
    /// The internal RC oscillator, calibrated (±500 ppm): used when no
    /// crystal is fitted, when the crystal is out of tolerance, or in `lfrc`
    /// builds.
    Rc,
    /// The 32.768 kHz crystal (about ±50 ppm).
    Crystal,
}

impl LfClock {
    pub fn name(&self) -> &'static str {
        match self {
            LfClock::Rc => "internal RC oscillator (±500 ppm)",
            LfClock::Crystal => "32.768 kHz crystal (±50 ppm)",
        }
    }
}

impl DeviceInfo {
    /// Decode a `GET_INFO` reply, accepting older firmware: without
    /// `lf_crystal_ppm`, without `lf_clock` as well, without `target_os`,
    /// and without `flavor` either (the missing fields are `None`).
    pub fn decode(data: &[u8]) -> Result<Self, postcard::Error> {
        #[derive(Deserialize)]
        struct Legacy {
            proto: u8,
            fw_version: (u8, u8, u8),
            board: heapless::String<24>,
            dev_id: Option<u64>,
            last_reset: ResetInfo,
        }
        #[derive(Deserialize)]
        struct WithFlavor {
            legacy: Legacy,
            flavor: Option<Flavor>,
        }
        #[derive(Deserialize)]
        struct WithOs {
            legacy: Legacy,
            flavor: Option<Flavor>,
            target_os: Option<TargetOs>,
        }
        #[derive(Deserialize)]
        struct WithLf {
            legacy: Legacy,
            flavor: Option<Flavor>,
            target_os: Option<TargetOs>,
            lf_clock: Option<LfClock>,
        }
        fn from_legacy(
            l: Legacy,
            flavor: Option<Flavor>,
            target_os: Option<TargetOs>,
            lf_clock: Option<LfClock>,
        ) -> DeviceInfo {
            DeviceInfo {
                proto: l.proto,
                fw_version: l.fw_version,
                board: l.board,
                dev_id: l.dev_id,
                last_reset: l.last_reset,
                flavor,
                target_os,
                lf_clock,
                lf_crystal_ppm: None,
            }
        }
        match postcard::from_bytes::<DeviceInfo>(data) {
            Ok(i) => Ok(i),
            Err(e) => {
                if let Ok(w) = postcard::from_bytes::<WithLf>(data) {
                    Ok(from_legacy(w.legacy, w.flavor, w.target_os, w.lf_clock))
                } else if let Ok(w) = postcard::from_bytes::<WithOs>(data) {
                    Ok(from_legacy(w.legacy, w.flavor, w.target_os, None))
                } else if let Ok(w) = postcard::from_bytes::<WithFlavor>(data) {
                    Ok(from_legacy(w.legacy, w.flavor, None, None))
                } else if let Ok(l) = postcard::from_bytes::<Legacy>(data) {
                    Ok(from_legacy(l, None, None, None))
                } else {
                    Err(e)
                }
            }
        }
    }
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

/// One reading of the receiver's two free-running counters
/// ([`request::GET_CLOCK_SAMPLE`]), one per clock:
/// - the 32 MHz crystal. The radio's carrier is synthesised from it, so the
///   counter's rate error in ppm is the carrier's frequency error in ppm.
/// - the low-frequency (32.768 kHz) clock, see [`LfClock`]. Bluetooth times
///   its radio events from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockSample {
    /// Free-running 1 MHz counter clocked from HFCLK (wraps after ~71 min).
    pub micros: u32,
    /// HFCLK was running from the crystal (not the internal RC oscillator)
    /// when the sample was taken.
    pub crystal: bool,
    /// The low-frequency clock, read at the same moment. Trailing optional
    /// field; `None` from older firmware that omits it.
    pub lf: Option<LfSample>,
}

/// The low-frequency half of a [`ClockSample`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfSample {
    /// Free-running counter clocked from the LFCLK at [`LF_HZ`]. It is
    /// [`LF_COUNTER_BITS`] wide (wraps after 512 s).
    pub ticks: u32,
    /// The LFCLK was running from the 32.768 kHz crystal (not the RC
    /// oscillator) when the sample was taken.
    pub crystal: bool,
}

/// Nominal rate of [`LfSample::ticks`].
pub const LF_HZ: f64 = 32_768.0;
/// Width of [`LfSample::ticks`] (an nRF RTC counter).
pub const LF_COUNTER_BITS: u32 = 24;

impl ClockSample {
    /// Decode a `GET_CLOCK_SAMPLE` reply, accepting firmware without `lf`.
    pub fn decode(data: &[u8]) -> Result<Self, postcard::Error> {
        #[derive(Deserialize)]
        struct Legacy {
            micros: u32,
            crystal: bool,
        }
        postcard::from_bytes::<ClockSample>(data).or_else(|e| {
            postcard::from_bytes::<Legacy>(data)
                .map(|l| ClockSample { micros: l.micros, crystal: l.crystal, lf: None })
                .map_err(|_| e)
        })
    }
}

pub const CLOCK_SAMPLE_MAX_LEN: usize = 16;

/// Bluetooth LE allows a transmitter's centre frequency to be off by at most
/// 150 kHz (Core 5.4 Vol 6 Part A §3.1): about 61 ppm at 2.44 GHz.
pub const BLE_MAX_CARRIER_OFFSET_KHZ: f64 = 150.0;
/// Mid-band carrier used to turn a crystal error into a carrier offset.
pub const BLE_MID_CARRIER_MHZ: f64 = 2440.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_state_round_trips_and_refuses_the_unknown() {
        for l in [LinkState::Idle, LinkState::Advertising, LinkState::Connected, LinkState::SessionActive] {
            assert_eq!(LinkState::decode(&[l as u8]), Some(l));
        }
        assert_eq!(LinkState::decode(&[]), None);
        assert_eq!(LinkState::decode(&[4]), None);
    }

    fn info(flavor: Option<Flavor>) -> DeviceInfo {
        DeviceInfo { target_os: None, ..info_os(flavor, None) }
    }

    fn info_full(lf_clock: Option<LfClock>) -> DeviceInfo {
        DeviceInfo { lf_clock, ..info_os(Some(Flavor::Dev), Some(TargetOs::Windows)) }
    }

    fn info_os(flavor: Option<Flavor>, target_os: Option<TargetOs>) -> DeviceInfo {
        DeviceInfo {
            proto: 1,
            fw_version: (0, 1, 0),
            board: heapless::String::try_from("nicenano").unwrap(),
            dev_id: Some(u64::MAX),
            last_reset: ResetInfo { resetreas: u32::MAX, panic: true },
            flavor,
            target_os,
            lf_clock: None,
            lf_crystal_ppm: None,
        }
    }

    #[test]
    fn device_info_fits_and_roundtrips() {
        let mut buf = [0u8; DEVICE_INFO_MAX_LEN];
        let i = DeviceInfo {
            lf_clock: Some(LfClock::Rc),
            lf_crystal_ppm: Some(i16::MIN),
            ..info_os(Some(Flavor::Release), Some(TargetOs::Bios))
        };
        let enc = postcard::to_slice(&i, &mut buf).unwrap();
        assert_eq!(DeviceInfo::decode(enc).unwrap(), i);
    }

    #[test]
    fn decodes_legacy_device_info() {
        let mut buf = [0u8; DEVICE_INFO_MAX_LEN];
        // Older firmware omitting `lf_crystal_ppm`: `Some(-120)` ([1, 239, 1]) missing.
        let checked = DeviceInfo { lf_crystal_ppm: Some(-120), ..info_full(Some(LfClock::Rc)) };
        let n = postcard::to_slice(&checked, &mut buf).unwrap().len();
        assert_eq!(DeviceInfo::decode(&buf[..n]).unwrap(), checked);
        assert_eq!(DeviceInfo::decode(&buf[..n - 3]).unwrap(), info_full(Some(LfClock::Rc)));
        // The rest below is `lf_crystal_ppm: None` (one 0 byte) plus older fields.
        // Older firmware omitting `lf_clock`: `Some(Crystal)` ([1, 1]) missing.
        let n = postcard::to_slice(&info_full(Some(LfClock::Crystal)), &mut buf).unwrap().len() - 1;
        assert_eq!(DeviceInfo::decode(&buf[..n]).unwrap(), info_full(Some(LfClock::Crystal)));
        assert_eq!(DeviceInfo::decode(&buf[..n - 2]).unwrap(), info_full(None));
        // Below: also `lf_clock: None` (one more 0 byte).
        let full = postcard::to_slice(&info_os(Some(Flavor::Dev), Some(TargetOs::Windows)), &mut buf).unwrap().len() - 2;
        // Older firmware omitting `target_os`: `Some(Windows)` ([1, 1]) missing.
        assert_eq!(DeviceInfo::decode(&buf[..full - 2]).unwrap(), info_os(Some(Flavor::Dev), None));
        // ...and omitting `flavor` as well: `Some(Dev)` ([1, 0]) missing.
        assert_eq!(DeviceInfo::decode(&buf[..full - 4]).unwrap(), info(None));
        // `target_os: None` is a single 0 byte.
        let n = postcard::to_slice(&info(Some(Flavor::Dev)), &mut buf).unwrap().len() - 2;
        assert_eq!(n, full - 1);
        assert_eq!(DeviceInfo::decode(&buf[..n]).unwrap(), info(Some(Flavor::Dev)));
    }

    /// Older hosts decode newer replies: postcard ignores trailing bytes.
    #[test]
    fn old_hosts_ignore_target_os() {
        #[derive(Deserialize, Debug, PartialEq)]
        struct OldInfo {
            proto: u8,
            fw_version: (u8, u8, u8),
            board: heapless::String<24>,
            dev_id: Option<u64>,
            last_reset: ResetInfo,
            flavor: Option<Flavor>,
        }
        let mut buf = [0u8; DEVICE_INFO_MAX_LEN];
        let enc = postcard::to_slice(&info_os(Some(Flavor::Release), Some(TargetOs::MacOs)), &mut buf).unwrap();
        let old: OldInfo = postcard::from_bytes(enc).unwrap();
        assert_eq!(old.flavor, Some(Flavor::Release));
    }

    #[test]
    fn clock_sample_fits() {
        let mut buf = [0u8; CLOCK_SAMPLE_MAX_LEN];
        let c = ClockSample { micros: u32::MAX, crystal: true, lf: Some(LfSample { ticks: u32::MAX, crystal: true }) };
        let enc = postcard::to_slice(&c, &mut buf).unwrap();
        assert_eq!(ClockSample::decode(enc).unwrap(), c);
        // Older firmware omitting `lf` sends only the first two fields.
        let n = postcard::to_slice(&ClockSample { lf: None, ..c }, &mut buf).unwrap().len();
        assert_eq!(ClockSample::decode(&buf[..n - 1]).unwrap(), ClockSample { lf: None, ..c });
        assert!(ClockSample::decode(&[]).is_err());
    }

    #[test]
    fn flavor_names() {
        for f in [Flavor::Dev, Flavor::Release] {
            assert_eq!(Flavor::parse(f.name()), Some(f));
        }
        assert_eq!(Flavor::parse("release\n"), Some(Flavor::Release));
        assert_eq!(Flavor::parse("x"), None);
    }

    #[test]
    fn flavor_marker_in_image() {
        let mut img = [0xFFu8; 64];
        img[10..10 + 23].copy_from_slice(b"HIDCAST-FLAVOR:release\0");
        assert_eq!(Flavor::from_image_bytes(&img), Some(Flavor::Release));
        img[10..10 + 19].copy_from_slice(b"HIDCAST-FLAVOR:dev\0");
        assert_eq!(Flavor::from_image_bytes(&img), Some(Flavor::Dev));
        assert_eq!(Flavor::from_image_bytes(&[0u8; 32]), None);
        assert_eq!(Flavor::from_image_bytes(b"HIDCAST-FLAVOR:dev"), None, "unterminated");
    }
}
