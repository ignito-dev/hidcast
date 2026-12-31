//! Management client for a running HIDCast receiver: vendor control requests
//! on the vendor-class (0xFF) interface, see [`hidcast_proto::usb`].

use std::time::Duration;

use hidcast_proto::os_detect::{OsFingerprint, FINGERPRINT_MAX_LEN};
use hidcast_proto::usb::{self, request, ClockSample, DeviceInfo, LinkState, CLOCK_SAMPLE_MAX_LEN, DEVICE_INFO_MAX_LEN, LINK_STATE_LEN};
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient, TransferError};
use nusb::MaybeFuture;

use crate::detect::{find_hidcast_devices, HidcastUsb};
use crate::error::{Error, Result};

const TIMEOUT: Duration = Duration::from_millis(1000);
const VENDOR_CLASS: u8 = 0xFF;

/// An open connection to a receiver's management interface.
pub struct Receiver {
    interface: nusb::Interface,
    iface_num: u8,
    pub serial_number: Option<String>,
}

/// Find the vendor interface number from the enumeration info, falling back
/// to the active configuration descriptor.
fn vendor_interface(info: &nusb::DeviceInfo, dev: &nusb::Device) -> Option<u8> {
    if let Some(i) = info.interfaces().find(|i| i.class() == VENDOR_CLASS) {
        return Some(i.interface_number());
    }
    let cfg = dev.active_configuration().ok()?;
    cfg.interfaces().find(|i| i.first_alt_setting().class() == VENDOR_CLASS).map(|i| i.interface_number())
}

impl Receiver {
    /// Open the only connected receiver, or the one with `serial`.
    pub fn open(serial: Option<&str>) -> Result<Self> {
        let mut devs = find_hidcast_devices();
        if let Some(s) = serial {
            devs.retain(|d| d.serial_number() == Some(s));
        }
        match devs.len() {
            0 => Err(Error::NoDevice { vid: usb::VID, pid: usb::PID }),
            1 => Self::open_device(&devs[0]),
            n => Err(Error::MultipleDevices(n)),
        }
    }

    pub fn open_device(d: &HidcastUsb) -> Result<Self> {
        let dev = d.info.open().wait().map_err(|e| Error::Usb(format!("open: {e}")))?;
        let iface_num = vendor_interface(&d.info, &dev).ok_or(Error::NoVendorInterface)?;
        let interface = dev
            .claim_interface(iface_num)
            .wait()
            .map_err(|e| Error::Usb(format!("claim interface {iface_num}: {e}")))?;
        Ok(Self { interface, iface_num, serial_number: d.serial_number().map(str::to_owned) })
    }

    fn out(&self, op: &'static str, req: u8, value: u16) -> Result<(), TransferError> {
        self.interface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Interface,
                    request: req,
                    value,
                    index: self.iface_num as u16,
                    data: &[],
                },
                TIMEOUT,
            )
            .wait()
            .inspect_err(|e| log::debug!("{op}: {e}"))
    }

    pub fn get_info(&self) -> Result<DeviceInfo> {
        let data = self
            .interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Interface,
                    request: request::GET_INFO,
                    value: 0,
                    index: self.iface_num as u16,
                    length: DEVICE_INFO_MAX_LEN as u16,
                },
                TIMEOUT,
            )
            .wait()
            .map_err(|source| Error::Transfer { op: "GET_INFO", source })?;
        decode_device_info(&data)
    }

    /// Ask the firmware to reboot into its bootloader. Only dev firmware
    /// accepts this over USB; release firmware stalls it, which is returned
    /// as [`Error::Refused`] (then use `LinkHandle::enter_bootloader` over
    /// BLE). The device usually drops off the bus before acknowledging, so
    /// disconnect-type errors are treated as success.
    pub fn enter_bootloader(&self) -> Result<()> {
        match self.out("ENTER_BOOTLOADER", request::ENTER_BOOTLOADER, 0) {
            Ok(()) => Ok(()),
            Err(TransferError::Stall) => Err(Error::Refused("ENTER_BOOTLOADER")),
            Err(TransferError::Disconnected | TransferError::Fault | TransferError::Cancelled | TransferError::Unknown(_)) => {
                Ok(())
            }
            Err(source) => Err(Error::Transfer { op: "ENTER_BOOTLOADER", source }),
        }
    }

    /// Dev firmware only: the OS fingerprint of the current USB enumeration
    /// ([`request::GET_OS_FINGERPRINT`]). Release firmware stalls it
    /// ([`Error::Refused`]).
    pub fn get_os_fingerprint(&self) -> Result<OsFingerprint> {
        let data = self.dev_in("GET_OS_FINGERPRINT", request::GET_OS_FINGERPRINT, FINGERPRINT_MAX_LEN)?;
        postcard::from_bytes(&data).map_err(|e| Error::BadDeviceInfo(format!("OS fingerprint: {e} ({} bytes)", data.len())))
    }

    /// Dev firmware only: one reading of the receiver's crystal-driven
    /// counter ([`request::GET_CLOCK_SAMPLE`]), see [`clock_error_ppm`].
    /// Release firmware (and older firmware without this request) stalls it
    /// ([`Error::Refused`]).
    pub fn get_clock_sample(&self) -> Result<ClockSample> {
        let data = self.dev_in("GET_CLOCK_SAMPLE", request::GET_CLOCK_SAMPLE, CLOCK_SAMPLE_MAX_LEN)?;
        ClockSample::decode(&data).map_err(|e| Error::BadDeviceInfo(format!("clock sample: {e} ({} bytes)", data.len())))
    }

    /// The receiver's Bluetooth link ([`request::GET_LINK`]). Receivers
    /// without `GET_LINK` support stall it ([`Error::Refused`]).
    pub fn get_link(&self) -> Result<LinkState> {
        let data = self.dev_in("GET_LINK", request::GET_LINK, LINK_STATE_LEN)?;
        LinkState::decode(&data).ok_or_else(|| Error::BadDeviceInfo(format!("link state: {data:02x?}")))
    }

    /// A vendor IN request that not every firmware supports (dev-only or
    /// optional requests): a stall is [`Error::Refused`].
    fn dev_in(&self, op: &'static str, req: u8, max_len: usize) -> Result<Vec<u8>> {
        let r = self
            .interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Interface,
                    request: req,
                    value: 0,
                    index: self.iface_num as u16,
                    length: max_len as u16,
                },
                TIMEOUT,
            )
            .wait();
        match r {
            Ok(d) => Ok(d),
            Err(TransferError::Stall) => Err(Error::Refused(op)),
            Err(source) => Err(Error::Transfer { op, source }),
        }
    }

    pub fn identify(&self) -> Result<()> {
        self.out("IDENTIFY", request::IDENTIFY, 0).map_err(|source| Error::Transfer { op: "IDENTIFY", source })
    }

    /// Bring-up test: type a fixed string (`mouse = false`) or wiggle the
    /// mouse (`mouse = true`) on the target.
    pub fn test_type(&self, mouse: bool) -> Result<()> {
        self.out("TEST_TYPE", request::TEST_TYPE, mouse as u16)
            .map_err(|source| Error::Transfer { op: "TEST_TYPE", source })
    }
}

/// Decode a `GET_INFO` reply, accepting older firmware that omits trailing
/// optional fields.
pub fn decode_device_info(data: &[u8]) -> Result<DeviceInfo> {
    DeviceInfo::decode(data).map_err(|e| Error::BadDeviceInfo(format!("{e} ({} bytes)", data.len())))
}

/// How fast the receiver's crystal runs relative to the host's clock, in
/// parts per million (positive = fast), from `(host seconds, counter)`
/// readings in time order. The counter is a `u32` of microseconds and may
/// wrap; readings must be less than one wrap (~71 min) apart. `None` with
/// fewer than two readings or no time span.
pub fn clock_error_ppm(samples: &[(f64, u32)]) -> Option<f64> {
    let dev = counter_seconds(samples.iter().map(|s| s.1), 1e6, 32);
    let pts: Vec<(f64, f64)> = samples.iter().zip(dev).map(|(s, d)| (s.0, d)).collect();
    rate_error_ppm(&pts)
}

/// Seconds since the first reading of a free-running counter that nominally
/// counts at `hz` and wraps at `bits` bits, from readings in time order less
/// than one wrap apart.
pub fn counter_seconds(counts: impl IntoIterator<Item = u32>, hz: f64, bits: u32) -> Vec<f64> {
    let mask = if bits >= 32 { u32::MAX } else { (1 << bits) - 1 };
    let mut prev = None;
    let mut total = 0u64;
    counts
        .into_iter()
        .map(|c| {
            total += u64::from(c.wrapping_sub(prev.unwrap_or(c)) & mask);
            prev = Some(c);
            total as f64 / hz
        })
        .collect()
}

/// How fast one clock runs relative to another, in parts per million
/// (positive = fast), from `(reference seconds, measured seconds)` readings:
/// the least-squares slope of measured against reference time. `None` with
/// fewer than two readings or no time span.
pub fn rate_error_ppm(pts: &[(f64, f64)]) -> Option<f64> {
    let n = pts.len() as f64;
    let mean_x = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_y = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = pts.iter().map(|p| (p.0 - mean_x).powi(2)).sum();
    let sxy: f64 = pts.iter().map(|p| (p.0 - mean_x) * (p.1 - mean_y)).sum();
    (pts.len() >= 2 && sxx > 0.0).then_some((sxy / sxx - 1.0) * 1e6)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readings every 0.25 s from a crystal `ppm` fast, with ±0.4 ms of
    /// alternating host-side timing jitter.
    fn readings(ppm: f64, start: u32, secs: f64) -> Vec<(f64, u32)> {
        (0..=(secs * 4.0) as u32)
            .map(|i| {
                let t = f64::from(i) * 0.25;
                let jitter = if i % 2 == 0 { 0.0004 } else { -0.0004 };
                let dev = (t * (1.0 + ppm / 1e6) * 1e6).round() as u64;
                (t + jitter, start.wrapping_add(dev as u32))
            })
            .collect()
    }

    #[test]
    fn clock_error_from_readings() {
        for ppm in [0.0, 12.0, -35.0, 180.0, -900.0] {
            let got = clock_error_ppm(&readings(ppm, 1000, 30.0)).unwrap();
            assert!((got - ppm).abs() < 2.0, "{ppm} ppm measured as {got}");
        }
        // The counter wrapping mid-run changes nothing.
        let got = clock_error_ppm(&readings(75.0, u32::MAX - 5_000_000, 30.0)).unwrap();
        assert!((got - 75.0).abs() < 2.0, "wrapped: {got}");
        assert_eq!(clock_error_ppm(&[]), None);
        assert_eq!(clock_error_ppm(&[(0.0, 5)]), None);
        assert_eq!(clock_error_ppm(&[(1.0, 5), (1.0, 9)]), None);
    }

    #[test]
    fn low_frequency_counter_wraps_at_24_bits() {
        // 32.768 kHz counter, 40 ppm slow, read every 0.25 s across a wrap.
        let start = (1u32 << 24) - 100_000;
        let host: Vec<f64> = (0..=120).map(|i| f64::from(i) * 0.25).collect();
        let counts = host.iter().map(|t| (start + (t * 32_768.0 * (1.0 - 40e-6)).round() as u32) & 0x00FF_FFFF);
        let dev = counter_seconds(counts, 32_768.0, 24);
        let pts: Vec<(f64, f64)> = host.iter().copied().zip(dev).collect();
        let got = rate_error_ppm(&pts).unwrap();
        assert!((got + 40.0).abs() < 2.0, "{got}");
    }

    #[test]
    fn device_info_roundtrip_and_garbage() {
        let info = DeviceInfo {
            proto: 1,
            fw_version: (0, 1, 2),
            board: heapless::String::try_from("nicenano").unwrap(),
            dev_id: Some(0xABCD),
            last_reset: Default::default(),
            flavor: Some(usb::Flavor::Release),
            target_os: None,
            lf_clock: Some(usb::LfClock::Crystal),
            lf_crystal_ppm: Some(12),
        };
        let mut buf = [0u8; DEVICE_INFO_MAX_LEN];
        let enc = postcard::to_slice(&info, &mut buf).unwrap();
        assert_eq!(decode_device_info(enc).unwrap(), info);
        assert!(decode_device_info(&[]).is_err());
        assert!(decode_device_info(&[1, 0, 1, 2, 200]).is_err());
    }
}
