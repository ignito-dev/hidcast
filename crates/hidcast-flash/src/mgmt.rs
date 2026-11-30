//! Management client for a running HIDCast receiver: vendor control requests
//! on the vendor-class (0xFF) interface, see [`hidcast_proto::usb`].

use std::time::Duration;

use hidcast_proto::os_detect::{OsFingerprint, FINGERPRINT_MAX_LEN};
use hidcast_proto::usb::{self, request, DeviceInfo, DEVICE_INFO_MAX_LEN};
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
        let r = self
            .interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Interface,
                    request: request::GET_OS_FINGERPRINT,
                    value: 0,
                    index: self.iface_num as u16,
                    length: FINGERPRINT_MAX_LEN as u16,
                },
                TIMEOUT,
            )
            .wait();
        let data = match r {
            Ok(d) => d,
            Err(TransferError::Stall) => return Err(Error::Refused("GET_OS_FINGERPRINT")),
            Err(source) => return Err(Error::Transfer { op: "GET_OS_FINGERPRINT", source }),
        };
        postcard::from_bytes(&data).map_err(|e| Error::BadDeviceInfo(format!("OS fingerprint: {e} ({} bytes)", data.len())))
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

/// Decode a `GET_INFO` reply (older firmware without `flavor` included).
pub fn decode_device_info(data: &[u8]) -> Result<DeviceInfo> {
    DeviceInfo::decode(data).map_err(|e| Error::BadDeviceInfo(format!("{e} ({} bytes)", data.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        let mut buf = [0u8; DEVICE_INFO_MAX_LEN];
        let enc = postcard::to_slice(&info, &mut buf).unwrap();
        assert_eq!(decode_device_info(enc).unwrap(), info);
        assert!(decode_device_info(&[]).is_err());
        assert!(decode_device_info(&[1, 0, 1, 2, 200]).is_err());
    }
}
